//! Standalone entry for tests; the product binary runs this as `demi shim`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    demi_shim::main(&args)
}
