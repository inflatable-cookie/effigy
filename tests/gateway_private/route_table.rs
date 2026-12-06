use std::{collections::BTreeMap, net::Ipv4Addr, path::Path};

use serde::{Deserialize, Serialize};

use super::route_table_fixture::{read, write};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManagedListenerRouteOwner {
    pub owner: String,
    pub runtime_generation: String,
    pub generation: String,
    pub address: String,
    pub route_tls: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RouteSource {
    Container,
    Task,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Route {
    pub domain: String,
    pub target: Option<String>,
    pub dns_ip: Option<Ipv4Addr>,
    pub tcp_port: Option<u16>,
    pub tcp_target: Option<String>,
    pub source: RouteSource,
    pub project: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_listener: Option<ManagedListenerRouteOwner>,
    pub tls: bool,
    pub registered: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct RouteTable {
    pub routes: BTreeMap<String, Route>,
}

impl RouteTable {
    pub(crate) fn new() -> Self {
        Self::default()
    }
    pub(crate) fn load(home: &Path) -> Result<Self, String> {
        serde_json::from_value(read(home)?).map_err(|error| error.to_string())
    }

    pub(crate) fn save(&self, home: &Path) -> Result<(), String> {
        write(
            home,
            serde_json::to_value(self).expect("serialize fixture routes"),
        )
    }

    pub(crate) fn lookup(&self, domain: &str) -> Option<&Route> {
        self.routes.get(domain)
    }

    pub(crate) fn upsert(&mut self, route: Route) {
        self.routes.insert(route.domain.clone(), route);
    }
}
