use std::collections::HashMap;

/// Build a `ServiceDeclaration` for catalog tests.
///
/// `params_toml` is a TOML document whose keys become the service parameters.
/// `variant` and `config` stay at every call site so the builder cannot hide
/// their defaults.
pub(crate) fn svc(
    name: &str,
    catalog: &str,
    params_toml: &str,
    variant: Option<&str>,
    config: Option<&str>,
) -> super::ServiceDeclaration {
    let params: HashMap<String, toml::Value> = if params_toml.trim().is_empty() {
        HashMap::new()
    } else {
        toml::from_str(params_toml).expect("service params must be valid TOML")
    };
    super::ServiceDeclaration {
        shm_size: None,
        name: name.to_string(),
        catalog: catalog.to_string(),
        params,
        variant: variant.map(str::to_owned),
        config: config.map(std::path::PathBuf::from),
    }
}
