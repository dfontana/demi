// No cfg(target_os): the same source must type-check on Linux and macOS.
use etcetera::BaseStrategy;
fn main() {
    let _ = notify_rust::Notification::new().summary("demi").body("agent w3 needs input").show();
    let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text("x"));
    let x = etcetera::base_strategy::Xdg::new().unwrap(); // XDG layout on both OSes (~/.config, ~/.local/state)
    println!("{:?} {:?}", x.config_dir(), x.state_dir());
}
