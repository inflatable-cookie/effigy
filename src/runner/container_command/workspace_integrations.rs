//! The order `container up` runs its runtime integrations in.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceIntegrationStep {
    Readiness,
    Permissions,
    Routes,
    HostIntegrations,
}

pub(super) const STEPS: [WorkspaceIntegrationStep; 4] = [
    WorkspaceIntegrationStep::Readiness,
    WorkspaceIntegrationStep::Permissions,
    WorkspaceIntegrationStep::Routes,
    WorkspaceIntegrationStep::HostIntegrations,
];
