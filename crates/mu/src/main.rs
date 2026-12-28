//! `mu.exe`: a thin client of the MUTHUR that the app runs. Everything it does is in `mu_protocol::client`, whose crate depends on
//! nothing of MUTHUR's core and on no provider; a test keeps it that way (`tests/adapters.rs`).
fn main() {
    mu_protocol::client::main();
}
