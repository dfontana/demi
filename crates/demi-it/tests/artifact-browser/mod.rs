use std::path::{Path, PathBuf};

use super::{Shelf, World, fs, launch, list, publish, record_stage_on_launch};

const KEY: &str = "browser-journey";
const MARKDOWN_KEY: &str = "markdown-large-index";
const MARKDOWN_ENTRY: &str = "large.md";
const FILES: &[&str] = &[
    "pages/review.html",
    "pages/linked.html",
    "media/chart.png",
    "media/review.css",
];

fn chromium_path() -> PathBuf {
    let chromium = PathBuf::from(
        std::env::var_os("DEMI_TEST_CHROMIUM")
            .expect("set DEMI_TEST_CHROMIUM to an absolute, cached chrome-headless-shell path"),
    );
    assert!(chromium.is_absolute() && chromium.is_file());
    assert_eq!(chromium.file_name().unwrap(), "chrome-headless-shell");
    chromium
}

fn run_browser(
    world: &World,
    chromium: &Path,
    browser_dir: &Path,
    phase: &str,
    url: &str,
    adapter_port: &str,
) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/artifact-browser/journey.cjs");
    let out = world
        .cmd("node")
        .env("XDG_CACHE_HOME", browser_dir.join("cache"))
        .env("XDG_RUNTIME_DIR", browser_dir)
        .env("TMPDIR", browser_dir)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=./no-session-bus")
        .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=./no-system-bus")
        .args([
            script.as_os_str(),
            chromium.as_os_str(),
            browser_dir.as_os_str(),
        ])
        .args([phase, url, adapter_port])
        .output()
        .expect("run the dependency-free browser test with Node");
    assert!(
        out.status.success(),
        "browser phase {phase}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    print!("{}", String::from_utf8_lossy(&out.stdout));
}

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
    let chromium = chromium_path();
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
    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    // Keep one browser-only hostname and port across desktop and phone so the
    // phones see the desktop's IndexedDB. The native run uses direct loopback
    // and a different profile. Headless Chromium uses an in-memory clipboard.
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "desktop",
        url,
        &adapter_port,
    );
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "current-phone",
        url,
        &adapter_port,
    );
    fixture(&inputs, true);
    let second = publish(&world, &id, KEY, "Deployment review, revised", FILES);
    assert_eq!(second["created"], false);
    assert_eq!(second["receipt"]["url"], url);
    run_browser(&world, &chromium, &browser_dir, "phone", url, &adapter_port);
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "native",
        url,
        &adapter_port,
    );
    world.check_script_exit("browser-reporter");
    world.stop_daemon();
}

pub(super) fn markdown_journey() {
    let chromium = chromium_path();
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
    let (id, stage) = launch(&world, "markdown-reporter", None);
    let inputs = stage.join(MARKDOWN_KEY);
    fs::create_dir_all(&inputs).unwrap();
    let prose = "This realistic synthetic Markdown paragraph stresses a long manifest without adding unusual markup. ".repeat(5);
    let paragraphs = (0..160)
        .map(|line| {
            if line == 0 {
                format!(
                    "This first paragraph contains the exact browser-local evidence phrase. {prose}"
                )
            } else {
                format!("Checkpoint {line:04}: {prose}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    fs::write(
        inputs.join(MARKDOWN_ENTRY),
        format!("# Large manifest review\n\n{paragraphs}\n"),
    )
    .unwrap();
    let published = publish(
        &world,
        &id,
        MARKDOWN_KEY,
        "Large Markdown review",
        &[MARKDOWN_ENTRY],
    );
    let url = published["receipt"]["url"].as_str().unwrap();
    assert!(shelf.path(url).starts_with("/r/"));

    let browser_dir = world.path("browser");
    fs::create_dir(&browser_dir).unwrap();
    let adapter_port = Shelf::ephemeral().0.port().to_string();
    run_browser(
        &world,
        &chromium,
        &browser_dir,
        "markdown",
        url,
        &adapter_port,
    );
    world.check_script_exit("markdown-reporter");
    world.stop_daemon();
}
