use crate::service_runtime::LocalServiceRuntime;
use sc_error::Error;

type DefaultRuntimeFactory = fn() -> Result<LocalServiceRuntime, Error>;

/// Hidden bounded hook used only by `atm-daemon-bootstrap`.
pub fn install_retained_runtime_factory_for_daemon_bootstrap(factory: DefaultRuntimeFactory) {
    crate::service_runtime_store::install_default_runtime_factory(factory);
}

/// Hidden bounded hook used only by `atm-runtime-test-support`.
pub fn install_retained_runtime_factory_for_test_support(factory: DefaultRuntimeFactory) {
    crate::service_runtime_store::install_default_runtime_factory(factory);
}
