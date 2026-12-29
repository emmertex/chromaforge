//! The plug-in manager is one per process, so a plug-in a test installs is still there for the next test. `Installed`
//! takes it out again when the test ends, also when an assertion fails. Tests run on parallel threads, so it also
//! holds the plug-in tests' turn (`FETCHER_TURN`) while it lives: no other plug-in test sees the plug-in meanwhile.
//! One `Installed` at a time per test: a second one made while the first lives waits for it forever, so scope each.

use crate::tests_plugin_updates::FETCHER_TURN;

/// A plug-in installed into the shared manager; uninstalled on drop.
pub(crate) struct Installed {
    id: String,
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl Installed {
    /// Takes the turn and answers for `id`: it is uninstalled on drop, whoever installs it (a test that installs
    /// through the `plugin.install` command rather than `new`).
    pub(crate) fn claim(id: &str) -> Installed {
        let turn = FETCHER_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        lcc_engine::cmd::plugins::use_in_memory_manager();
        Installed { id: id.to_string(), _turn: turn }
    }

    /// Installs `module` (whose manifest id is `id`) into the in-memory manager.
    pub(crate) fn new(id: &str, module: &[u8]) -> Installed {
        // Claimed first: a module that half-installs is still cleaned up.
        let guard = Installed::claim(id);
        let mut manager = lcc_engine::cmd::plugins::manager();
        let result = manager.as_mut().map(|m| m.install_bytes(module, None, false).map(|_| ()));
        assert!(matches!(result, Some(Ok(()))), "{id} installs: {:?}", result.and_then(|r| r.err()));
        drop(manager);
        guard
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        if let Some(m) = lcc_engine::cmd::plugins::manager().as_mut() {
            let _ = m.uninstall(&self.id);
        }
    }
}

fn is_installed(id: &str) -> bool {
    lcc_engine::cmd::plugins::manager().as_ref().is_some_and(|m| m.get(id).is_some())
}

fn module(id: &str) -> Vec<u8> {
    let manifest = format!(r#"{{"id":"{id}","name":"Guard","version":"1.0.0"}}"#);
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))))"#,
        m = manifest.replace('"', "\\\""),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

#[test]
fn a_plugin_a_test_installed_is_gone_when_the_test_ends_even_when_it_panicked() {
    const ID: &str = "test.uileak";
    let ended = std::panic::catch_unwind(|| {
        let _plugin = Installed::new(ID, &module(ID));
        assert!(is_installed(ID), "installed while the test runs");
        panic!("an assertion failing mid-test");
    });
    assert!(ended.is_err(), "the test body panicked");
    assert!(!is_installed(ID), "the shared manager lists nothing the test installed");

    {
        let _plugin = Installed::new(ID, &module(ID));
        assert!(is_installed(ID));
    }
    assert!(!is_installed(ID), "and the same when the test passes");
}
