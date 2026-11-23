fn main() {
    if let Some(code) = demi::try_guard_entry() {
        std::process::exit(code);
    }
    std::process::exit(demi::main(std::env::args().collect()));
}
