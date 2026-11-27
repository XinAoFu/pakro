use std::sync::Arc;
use std::sync::LazyLock as Lazy;

use crate::args::{BackendArg, BackendResolution};
use crate::backend::{Backend, BackendMap};

pub(crate) mod python;

pub static CORE_PLUGINS: Lazy<BackendMap> = Lazy::new(|| {
    let plugins: Vec<Arc<dyn Backend>> = vec![Arc::new(python::PythonPlugin::new())];
    plugins
        .into_iter()
        .map(|p| (p.id().to_string(), p))
        .collect()
});

pub(crate) fn new_backend_arg(tool_name: &str) -> BackendArg {
    BackendArg::new_raw(
        tool_name.to_string(),
        Some(format!("core:{tool_name}")),
        tool_name.to_string(),
        None,
        BackendResolution::new(true),
    )
}
