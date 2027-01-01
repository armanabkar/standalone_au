//! Binary entry point. All logic lives in the library crate
//! (`standalone_au`), so the headless tests can link it
//! without a unit-test harness fighting the GUI app.

fn main() {
    standalone_au::run();
}
