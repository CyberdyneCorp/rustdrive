//! The one wasmtime [`Engine`] of the hooks role.

use std::time::Duration;

use wasmtime::{Config, Engine, OptLevel, Strategy};

/// How often the epoch ticker advances the engine's epoch; run budgets are counted in ticks.
pub const EPOCH_TICK_MS: u64 = 10;

/// An engine for untrusted components: the component model on cranelift (async host calls
/// are always available in this wasmtime), fuel metering and epoch interruption. Each run
/// gets its own `Store` with its fuel and deadline (`limits`).
pub fn engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .strategy(Strategy::Cranelift)
        .cranelift_opt_level(OptLevel::Speed)
        .wasm_component_model(true)
        .consume_fuel(true)
        .epoch_interruption(true);
    Engine::new(&config)
}

/// Starts the thread that advances `engine`'s epoch every [`EPOCH_TICK_MS`]; it ends once the
/// engine is dropped.
pub fn start_epoch_ticker(engine: &Engine) -> std::io::Result<()> {
    let engine = engine.weak();
    std::thread::Builder::new()
        .name("hooks-epoch".into())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_refuses_a_core_module_as_a_component() {
        let engine = engine().unwrap();
        // The smallest core module: magic and version 1. A component has layer 1.
        let core = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        assert!(wasmtime::component::Component::new(&engine, core).is_err());
        assert!(wasmtime::component::Component::new(&engine, b"not wasm").is_err());
    }
}
