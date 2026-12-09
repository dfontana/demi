use std::path::Path;

use super::{Shelf, World, fs, launch, list, publish, record_stage_on_launch};

const KEY: &str = "browser-journey";
const FILES: &[&str] = &[
    "pages/review.html",
    "pages/linked.html",
    "media/chart.png",
    "media/review.css",
];

fn fixture(inputs: &Path, updated: bool) {
    let status = if updated { "updated" } else { "sample" };
    fs::write(
        inputs.join(FILES[0]),
        format!(
            r##"<!doctype html><html><head><title>Browser fixture</title>
<link rel="stylesheet" href="../media/review.css"></head><body>
<section><h1>Deployment review</h1>
<p id="opening">A plain sample sentence for selecting words.</p></section>
<p id="reference-decoy">🧪 exact threshold or exact threshold?</p>
<figure><img src="../media/chart.png" alt="Deployment chart"><figcaption><p>Deployment chart</p></figcaption></figure>
<p><a href="linked.html">Linked appendix</a> · <a href="#later">Jump to later heading</a></p>
<div class="spacer" role="presentation"></div>
<h2 id="later">Later heading</h2><p>The {status} acceptance criteria belong here.</p>
<p id="reference">🧪 exact threshold or exact threshold?</p>
<script>document.body.dataset.authorScriptRan = 'yes'</script>
</body></html>"##,
        ),
    )
    .unwrap();
}

pub(super) fn journey() {
    let chromium = std::env::var_os("DEMI_TEST_CHROMIUM")
        .expect("set DEMI_TEST_CHROMIUM to an absolute, cached chrome-headless-shell path");
    let chromium = Path::new(&chromium);
    assert!(chromium.is_absolute() && chromium.is_file());
    assert_eq!(chromium.file_name().unwrap(), "chrome-headless-shell");

    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );
    let (id, stage) = launch(&world, "browser-reporter", None);
    let inputs = stage.join(KEY);
    fs::create_dir_all(inputs.join("pages")).unwrap();
    fs::create_dir_all(inputs.join("media")).unwrap();
    fixture(&inputs, false);
    fs::write(inputs.join(FILES[1]), "<h1>Passive appendix</h1>").unwrap();
    fs::write(inputs.join(FILES[2]), include_bytes!("chart.png")).unwrap();
    fs::write(
        inputs.join(FILES[3]),
        "p { color: rgb(24, 49, 84); }\n\
         .spacer { height: 1400px; }\n\
         #opening[style] { display: none; }\n\
         #opening { outline: none !important; }",
    )
    .unwrap();
    let first = publish(&world, &id, KEY, "Deployment review", FILES);
    let url = first["receipt"]["url"].as_str().unwrap();
    assert!(shelf.path(url).starts_with("/r/"));
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/artifact-browser/journey.cjs");
    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    // Keep one browser-only hostname and port across desktop and phone so the
    // phones see the desktop's IndexedDB. The native run uses direct loopback
    // and a different profile. Headless Chromium uses an in-memory clipboard.
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    let run = |phase: &str| {
        let out = world
            .cmd("node")
            .env("XDG_CACHE_HOME", browser_dir.join("cache"))
            .env("XDG_RUNTIME_DIR", &browser_dir)
            .env("TMPDIR", &browser_dir)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=./no-session-bus")
            .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=./no-system-bus")
            .args([
                script.as_os_str(),
                chromium.as_os_str(),
                browser_dir.as_os_str(),
            ])
            .args([phase, url, &adapter_port])
            .output()
            .expect("run the dependency-free browser test with Node");
        assert!(
            out.status.success(),
            "browser phase {phase}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        print!("{}", String::from_utf8_lossy(&out.stdout));
    };
    run("desktop");
    run("current-phone");
    fixture(&inputs, true);
    let second = publish(&world, &id, KEY, "Deployment review, revised", FILES);
    assert_eq!(second["created"], false);
    assert_eq!(second["receipt"]["url"], url);
    run("phone");
    run("native");
    world.check_script_exit("browser-reporter");
    world.stop_daemon();
}
