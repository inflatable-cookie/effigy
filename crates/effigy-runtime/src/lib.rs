pub mod container_manager;
pub mod data;
mod error;
pub mod qa_group_status;
pub mod read;
pub mod session;
pub mod shell;
pub mod signals;
pub mod write;

pub use error::{Capability, EffigyRuntimeError};

#[cfg(test)]
pub(crate) mod test_support {
    use effigy_containers::EffectiveContainerPolicy;

    pub(crate) fn generated_policy(name: &str) -> EffectiveContainerPolicy {
        EffectiveContainerPolicy {
            name: name.to_owned(),
            project_name: format!("{name}-project"),
            dns_domain: None,
            dns_tls: false,
            dns_port: None,
            dns_routes: vec![],
            ..effigy_containers::test_policy(std::path::Path::new("/tmp"))
        }
    }
}
