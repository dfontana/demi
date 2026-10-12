//! Isolated Component Model experiment. Never exposes WASI or native workspace access.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, component::Component};

wasmtime::component::bindgen!({
    path: "wit",
    world: "readonly-tool",
    imports: { default: async | trappable },
    exports: { default: async },
});

const MEMORY_BYTES: usize = 64 * 1024;
const FUEL: u64 = 1_000_000;
const HOST_DEADLINE: Duration = Duration::from_millis(20);

struct State {
    limits: StoreLimits,
    /// A scoped fixture grant, not a guest-specified path or a filesystem handle.
    grant: Option<(u32, u32)>,
    stall_host: bool,
    host_started: Option<Arc<Notify>>,
}

impl demi::spike::fixture::Host for State {
    async fn read(&mut self, key: u32) -> wasmtime::Result<u32> {
        // All calls check the current grant; an ungranted key returns no data.
        tokio::time::timeout(HOST_DEADLINE, async {
            if self.stall_host {
                if let Some(signal) = &self.host_started {
                    signal.notify_one();
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Ok(self
                .grant
                .filter(|(allowed, _)| *allowed == key)
                .map_or(0, |(_, value)| value))
        })
        .await
        .map_err(|_| wasmtime::Error::msg("mediated fixture read exceeded host-call deadline"))?
    }
}

/// Compile from untrusted bytes. No WASI linker, ambient imports or credentials.
pub fn engine(fuel: bool) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.max_wasm_stack(512 * 1024);
    config.async_stack_size(1024 * 1024);
    config.epoch_interruption(true);
    config.consume_fuel(fuel);
    Engine::new(&config)
}

pub fn compile(engine: &Engine, bytes: &[u8]) -> wasmtime::Result<Component> {
    Component::new(engine, bytes).map_err(|error| {
        wasmtime::Error::msg(format!("invalid or unsupported component bytes: {error:#}"))
    })
}

/// Return typed WIT result. Deadline is enforced by a separate epoch ticker AND
/// an async timeout (the latter covers yields and async host imports).
/// Dropping this future is cancellation, not undo of host-side effects.
struct EpochTicker {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EpochTicker {
    fn start(engine: Engine) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !signal.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
                engine.increment_epoch();
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub async fn invoke(
    engine: &Engine,
    component: &Component,
    grant: Option<(u32, u32)>,
    key: u32,
    stall_host: bool,
    deadline: Duration,
    fuel: bool,
) -> wasmtime::Result<u32> {
    invoke_with_signal(
        engine, component, grant, key, stall_host, deadline, fuel, None,
    )
    .await
}

// The signal is test instrumentation: it proves an abort happens *during* an async host wait.
#[allow(clippy::too_many_arguments)]
async fn invoke_with_signal(
    engine: &Engine,
    component: &Component,
    grant: Option<(u32, u32)>,
    key: u32,
    stall_host: bool,
    deadline: Duration,
    fuel: bool,
    host_started: Option<Arc<Notify>>,
) -> wasmtime::Result<u32> {
    let limits = StoreLimitsBuilder::new()
        .memory_size(MEMORY_BYTES)
        .memories(1)
        .tables(1)
        .table_elements(2)
        .instances(4)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(
        engine,
        State {
            limits,
            grant,
            stall_host,
            host_started,
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_epoch_deadline(1);
    store.epoch_deadline_async_yield_and_update(1);
    if fuel {
        store.set_fuel(FUEL)?;
    }
    let mut linker = wasmtime::component::Linker::new(engine);
    ReadonlyTool::add_to_linker::<_, wasmtime::component::HasSelf<State>>(&mut linker, |state| {
        state
    })?;
    let _ticker = EpochTicker::start(engine.clone());
    let result = tokio::time::timeout(deadline, async {
        let instance = ReadonlyTool::instantiate_async(&mut store, component, &linker)
            .await
            .map_err(|error| {
                wasmtime::Error::msg(format!("component ABI/import mismatch: {error:#}"))
            })?;
        instance.call_run(&mut store, key).await
    })
    .await;
    result.map_err(|_| wasmtime::Error::msg("guest wall-clock deadline exceeded"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = include_str!("../fixtures/readonly.wat");
    const SHORT: Duration = Duration::from_millis(35);

    fn component(engine: &Engine, text: &str) -> Component {
        compile(engine, &wat::parse_str(text).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn grant_is_checked_on_each_read() {
        let engine = engine(true).unwrap();
        let guest = component(&engine, BASE);
        assert_eq!(
            invoke(&engine, &guest, Some((7, 42)), 7, false, SHORT, true)
                .await
                .unwrap(),
            42
        );
        assert_eq!(
            invoke(&engine, &guest, Some((7, 42)), 8, false, SHORT, true)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            invoke(&engine, &guest, None, 7, false, SHORT, true)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn rejects_undeclared_imports_and_wrong_abi() {
        let engine = engine(true).unwrap();
        for import in [
            "wasi:filesystem/types@0.2.0",
            "wasi:sockets/tcp@0.2.0",
            "wasi:cli/environment@0.2.0",
            "wasi:cli/run@0.2.0",
        ] {
            let text = BASE.replacen("  (type $fixture", &format!("  (import \"{import}\" (func (param \"key\" u32) (result u32)))\n  (type $fixture"), 1);
            let guest = component(&engine, &text);
            let error = invoke(&engine, &guest, Some((7, 42)), 7, false, SHORT, true)
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains(import), "{error:#}");
        }
        let version = BASE.replace("demi:spike/fixture@0.1.0", "demi:spike/fixture@0.2.0");
        let error = invoke(
            &engine,
            &component(&engine, &version),
            None,
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("demi:spike/fixture@0.2.0"),
            "{error:#}"
        );
        let wrong = BASE.replace(
            "(export \"run\") (type $run-type)",
            "(export \"wrong\") (type $run-type)",
        );
        let error = invoke(
            &engine,
            &component(&engine, &wrong),
            None,
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("run"), "{error:#}");
    }

    #[test]
    fn rejects_malformed_bytes() {
        assert!(
            compile(&engine(true).unwrap(), b"not a wasm component")
                .err()
                .unwrap()
                .to_string()
                .contains("invalid or unsupported")
        );
    }

    #[tokio::test]
    async fn rejects_initial_memory_and_growth() {
        let engine = engine(true).unwrap();
        let initial = BASE.replace("(memory 1 2)", "(memory 2 2)");
        let error = invoke(
            &engine,
            &component(&engine, &initial),
            Some((7, 42)),
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("memory"), "{error:#}");
        let growth = BASE.replace(
            "(call $host_read)",
            "(drop (memory.grow (i32.const 1)))\n      (call $host_read)",
        );
        let error = invoke(
            &engine,
            &component(&engine, &growth),
            Some((7, 42)),
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("memory"), "{error:#}");
    }

    #[tokio::test]
    async fn rejects_oversized_table_and_growth() {
        let engine = engine(true).unwrap();
        let initial = BASE.replace("(memory 1 2)", "(memory 1 2)\n    (table 3 4 funcref)");
        let error = invoke(
            &engine,
            &component(&engine, &initial),
            None,
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("table"), "{error:#}");
        let growth = BASE
            .replace("(memory 1 2)", "(memory 1 2)\n    (table 1 4 funcref)")
            .replace(
                "(call $host_read)",
                "(drop (table.grow (ref.null func) (i32.const 2)))\n      (call $host_read)",
            );
        let error = invoke(
            &engine,
            &component(&engine, &growth),
            None,
            7,
            false,
            SHORT,
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("table"), "{error:#}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn noncooperative_guest_times_out_and_can_be_cancelled() {
        let engine = engine(false).unwrap();
        let loop_guest = BASE.replace(
            "(call $host_read)",
            "(loop $spin (br $spin))\n      (call $host_read)",
        );
        let guest = component(&engine, &loop_guest);
        let error = invoke(&engine, &guest, None, 7, false, SHORT, false)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("deadline"), "{error:#}");
        let task = tokio::spawn(async move {
            invoke(
                &engine,
                &guest,
                None,
                7,
                false,
                Duration::from_secs(5),
                false,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let heartbeat = tokio::spawn(async { 1 });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), heartbeat)
                .await
                .unwrap()
                .unwrap(),
            1,
            "an infinite guest must yield to unrelated async work"
        );
        assert!(!task.is_finished(), "spin guest unexpectedly completed");
        task.abort();
        let join = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap();
        assert!(join.unwrap_err().is_cancelled()); // Not a rollback of host effects.
    }

    #[tokio::test]
    async fn fuel_bounds_noncooperative_guest_independently_of_clock() {
        let engine = engine(true).unwrap();
        let guest = component(
            &engine,
            &BASE.replace(
                "(call $host_read)",
                "(loop $spin (br $spin))\n      (call $host_read)",
            ),
        );
        let error = invoke(
            &engine,
            &guest,
            None,
            7,
            false,
            Duration::from_secs(1),
            true,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("fuel"), "{error:#}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abort_during_async_host_import_does_not_starve_other_tasks() {
        let engine = engine(false).unwrap();
        let guest = component(&engine, BASE);
        let host_started = Arc::new(Notify::new());
        let wait_for_host = host_started.notified();
        let host_signal = Arc::clone(&host_started);
        let task = tokio::spawn(async move {
            invoke_with_signal(
                &engine,
                &guest,
                Some((7, 42)),
                7,
                true,
                Duration::from_secs(5),
                false,
                Some(host_signal),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), wait_for_host)
            .await
            .expect("the guest entered the mediated async host import");
        let heartbeat = tokio::spawn(async { 1 });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), heartbeat)
                .await
                .unwrap()
                .unwrap(),
            1
        );
        assert!(
            !task.is_finished(),
            "host import was not waiting when cancelled"
        );
        task.abort();
        let join = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap();
        assert!(join.unwrap_err().is_cancelled()); // This cannot undo already-started host effects.
    }

    #[tokio::test]
    async fn blocked_host_import_has_its_own_deadline() {
        let engine = engine(true).unwrap();
        let error = invoke(
            &engine,
            &component(&engine, BASE),
            Some((7, 42)),
            7,
            true,
            Duration::from_secs(1),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("host-call deadline"),
            "{error:#}"
        );
    }
}
