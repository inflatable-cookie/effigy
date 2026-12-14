#![allow(unused_imports)]

#[path = "support/compose_migration.rs"]
mod compose_migration;
#[path = "support/scoped_env.rs"]
mod env_test_support;
#[path = "support/host_lifecycle.rs"]
mod host_lifecycle;
#[path = "support/route_table_fixture.rs"]
mod route_table_fixture;

#[path = "gateway_private/adapterless_cleanup.rs"]
mod adapterless_cleanup;
#[path = "gateway_private/adapterless_listener.rs"]
mod adapterless_listener;
#[path = "gateway_private/environment_switch.rs"]
mod environment_switch;
#[path = "gateway_private/fixture_sweep.rs"]
mod fixture_sweep;
#[path = "gateway_private/host_processes.rs"]
mod host_processes;
#[path = "gateway_private/lifecycle.rs"]
mod lifecycle;
#[path = "gateway_private/managed_host_replacement.rs"]
mod managed_host_replacement;
#[path = "gateway_private/managed_matrix.rs"]
mod managed_matrix;
#[path = "gateway_private/plain_sessions.rs"]
mod plain_sessions;
#[path = "gateway_private/route_table.rs"]
mod route_table;
#[path = "gateway_private/routing.rs"]
mod routing;
#[path = "gateway_private/sibling_environment.rs"]
mod sibling_environment;
#[path = "gateway_private/support/mod.rs"]
mod support;

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;
use route_table::{Route, RouteSource, RouteTable};
use serde_json::Value;
use support::*;
use time::OffsetDateTime;

#[test]
#[ignore = "launched only by the managed host listener public CLI proof"]
fn managed_listener_fixture_child() {
    support::run_managed_listener_fixture_child();
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "failure actor; launched only by its fixture cleanup proof"]
fn detached_gateway_failure_actor() {
    lifecycle::run_detached_gateway_failure_actor();
}
