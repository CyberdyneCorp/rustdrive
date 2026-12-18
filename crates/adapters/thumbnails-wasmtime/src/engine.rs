//! The wasmtime [`Engine`] of the thumbnail renderer: core modules only, compiled by
//! cranelift, interrupted by epochs and, when a fuel limit is set, metered.

use std::time::Duration;

use wasmtime::{Config, Engine, OptLevel, Strategy};

/// How often the epoch ticker advances the engine's epoch; deadlines are checked at each tick.
pub const EPOCH_TICK_MS: u64 = 10;

/// An engine for the decoder module. Fuel metering costs CPU on every instruction, so it is on
/// only when a fuel limit is set; the deadline alone bounds the time.
pub fn engine(fuel: bool) -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .strategy(Strategy::Cranelift)
        .cranelift_opt_level(OptLevel::Speed)
        .wasm_component_model(false)
        .consume_fuel(fuel)
        .epoch_interruption(true);
    Engine::new(&config)
}

/// Starts the thread that advances `engine`'s epoch every [`EPOCH_TICK_MS`]; it ends once the
/// engine is dropped.
pub fn start_epoch_ticker(engine: &Engine) -> std::io::Result<()> {
    let engine = engine.weak();
    std::thread::Builder::new()
        .name("thumbnails-epoch".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                match engine.upgrade() {
                    Some(engine) => engine.increment_epoch(),
                    None => return,
                }
            }
        })?;
    Ok(())
}
