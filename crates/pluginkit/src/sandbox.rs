//! The wasmi sandbox untrusted modules run in: the engine's configuration, what one instance may
//! hold, and calls handed their fuel in slices, so the host can stop them between slices.

use wasmi::{
    CompilationMode, Config, EnforcedLimits, Engine, Store, StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc, TypedResumableCall,
    TypedResumableCallHostTrap, WasmParams, WasmResults,
};

/// Fuel handed out per slice; between slices the host checks its deadline and cancel flags.
pub const FUEL_SLICE: u64 = 20_000_000;
/// Tables one instance may have, and elements each may hold.
pub const MAX_TABLES: usize = 4;
pub const MAX_TABLE_ELEMENTS: usize = 100_000;

/// The engine untrusted modules are compiled by: fuel metered, strict module limits, calls nested at
/// most `max_recursion_depth` deep (at least 16).
pub fn engine(max_recursion_depth: usize) -> Engine {
    let mut config = Config::default();
    config.consume_fuel(true).enforced_limits(EnforcedLimits::strict()).set_max_recursion_depth(max_recursion_depth.max(16));
    // Translate every function now: lazy translation is charged to the first call that runs a
    // function, and running out of fuel there cannot be resumed, so calls failed at a slice's end.
    config.compilation_mode(CompilationMode::Eager);
    Engine::new(&config)
}

/// What one instance may hold: one linear memory of at most `max_memory_bytes`, and capped tables.
pub fn store_limits(max_memory_bytes: usize) -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(max_memory_bytes)
        .memories(1)
        .tables(MAX_TABLES)
        .table_elements(MAX_TABLE_ELEMENTS)
        .instances(1)
        .build()
}

/// What a wasmi error means to a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The instruction budget ran out.
    Fuel,
    /// The module asks for more memory than it may have.
    Memory,
    Trap(String),
}

pub fn fault(e: &wasmi::Error) -> Fault {
    use wasmi::errors::{ErrorKind, InstantiationError, MemoryError};
    if e.as_trap_code() == Some(TrapCode::OutOfFuel) {
        return Fault::Fuel;
    }
    match e.kind() {
        ErrorKind::Memory(MemoryError::ResourceLimiterDeniedAllocation)
        | ErrorKind::Instantiation(InstantiationError::FailedToInstantiateMemory(MemoryError::ResourceLimiterDeniedAllocation)) => Fault::Memory,
        _ => Fault::Trap(e.to_string()),
    }
}

/// Why a sliced call did not finish.
#[derive(Debug)]
pub enum Stop<E> {
    /// The fuel given to the call ran out.
    Fuel,
    /// The module trapped, or the runtime refused the call.
    Wasm(wasmi::Error),
    /// The host stopped it.
    Host(E),
}

/// Calls `f` with at most `fuel` instructions, handed out `slice` at a time (more only when one step
/// needs more). `between` runs before each further slice and stops the call by failing; `host`
/// answers a host function's trap and resumes the call. Returns the result and the fuel not used.
#[allow(clippy::too_many_arguments)]
pub fn call_sliced<T, P: WasmParams, R: WasmResults, E>(
    store: &mut Store<T>,
    f: &TypedFunc<P, R>,
    params: P,
    fuel: u64,
    slice: u64,
    mut between: impl FnMut() -> Result<(), E>,
    mut host: impl FnMut(&mut Store<T>, TypedResumableCallHostTrap<R>) -> Result<TypedResumableCall<R>, E>,
) -> Result<(R, u64), Stop<E>> {
    let mut left = fuel;
    let give = left.min(slice);
    left -= give;
    store.set_fuel(give).map_err(Stop::Wasm)?;
    let mut call = f.call_resumable(&mut *store, params).map_err(Stop::Wasm)?;
    loop {
        match call {
            TypedResumableCall::Finished(r) => {
                let rest = store.get_fuel().unwrap_or(0);
                return Ok((r, left.saturating_add(rest)));
            }
            TypedResumableCall::HostTrap(inv) => call = host(store, inv).map_err(Stop::Host)?,
            TypedResumableCall::OutOfFuel(inv) => {
                let need = inv.required_fuel();
                // what the slice had left over (less than the next step needs) is still the call's
                left = left.saturating_add(store.get_fuel().unwrap_or(0));
                if left == 0 || need > left {
                    return Err(Stop::Fuel);
                }
                between().map_err(Stop::Host)?;
                let give = left.min(slice.max(need));
                left -= give;
                store.set_fuel(give).map_err(Stop::Wasm)?;
                call = inv.resume(&mut *store).map_err(Stop::Wasm)?;
            }
        }
    }
}

/// The runtime panicked while working on a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panicked;

/// Runs `f`, which works on an untrusted module: a panic of the runtime is an error, not a crash.
pub fn guarded<R>(f: impl FnOnce() -> R) -> Result<R, Panicked> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| Panicked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmi::{Linker, Module};

    /// A store (limited as a host's are) holding an instance of `wat`, and its export `f`.
    fn instance(wat: &str, max_memory: usize) -> Result<(Store<StoreLimits>, TypedFunc<i32, i32>), Fault> {
        let engine = engine(64);
        let module = Module::new(&engine, wat::parse_str(wat).unwrap()).unwrap();
        let mut store = Store::new(&engine, store_limits(max_memory));
        store.limiter(|l| l);
        store.set_fuel(1_000_000).unwrap();
        let instance = Linker::new(&engine).instantiate_and_start(&mut store, &module).map_err(|e| fault(&e))?;
        let f = instance.get_typed_func::<i32, i32>(&store, "f").unwrap();
        Ok((store, f))
    }

    /// Counts its argument down to 0.
    const LOOP: &str = r#"(module (func (export "f") (param $n i32) (result i32)
        (block $d (loop $l
          (br_if $d (i32.eqz (local.get $n)))
          (local.set $n (i32.sub (local.get $n) (i32.const 1)))
          (br $l)))
        (i32.const 7)))"#;

    /// `LOOP` under `fuel`, handed out `slice` at a time: the result with the fuel left, and how often `between` ran.
    fn count(fuel: u64, slice: u64) -> (Result<(i32, u64), Stop<()>>, u32) {
        let (mut store, f) = instance(LOOP, 1 << 16).unwrap();
        let mut slices = 0;
        let between = || {
            slices += 1;
            Ok(())
        };
        let out = call_sliced(&mut store, &f, 10_000, fuel, slice, between, |_, _| Err(()));
        (out, slices)
    }

    #[test]
    fn slicing_the_fuel_changes_neither_the_budget_nor_what_is_left() {
        let (whole, slices) = count(1_000_000, u64::MAX);
        let (result, left) = whole.unwrap();
        assert_eq!((result, slices), (7, 0));
        let needed = 1_000_000 - left;
        for slice in [u64::MAX, needed, needed - 1, 1_000, 7, 1] {
            let (exact, _) = count(needed, slice);
            assert!(matches!(exact, Ok((7, 0))), "slice {slice}: {exact:?}");
            let (short, _) = count(needed - 1, slice);
            assert!(matches!(short, Err(Stop::Fuel)), "slice {slice}: {short:?}");
        }
        assert!(count(needed, 1_000).1 > 1, "it was sliced");
        assert!(matches!(count(0, 1_000).0, Err(Stop::Fuel)));
    }

    #[test]
    fn a_call_is_stopped_between_slices() {
        let (mut store, f) = instance(LOOP, 1 << 16).unwrap();
        let out = call_sliced(&mut store, &f, 10_000, 1_000_000, 1_000, || Err("stop"), |_, _| Err("host"));
        assert!(matches!(out, Err(Stop::Host("stop"))), "{out:?}");
    }

    #[test]
    fn memory_is_held_to_the_cap_and_one_memory_to_an_instance() {
        let with = |pages: u32| format!(r#"(module (memory {pages}) (func (export "f") (param i32) (result i32) (memory.grow (local.get 0))))"#);
        let cap = 4 * 65_536;
        let (mut store, grow) = instance(&with(4), cap).unwrap();
        assert_eq!(grow.call(&mut store, 1).unwrap(), -1, "no growth past the cap");
        let (mut store, grow) = instance(&with(3), cap).unwrap();
        assert_eq!((grow.call(&mut store, 1).unwrap(), grow.call(&mut store, 1).unwrap()), (3, -1), "up to it");
        assert!(matches!(instance(&with(5), cap), Err(Fault::Memory)));
    }

    #[test]
    fn a_panic_of_the_runtime_is_an_error() {
        assert_eq!(guarded(|| 1), Ok(1));
        assert_eq!(guarded(|| -> u32 { std::panic::panic_any("runtime bug") }), Err(Panicked));
    }
}
