//! The config command's rendering: which request renders which payload, and
//! the generated reference/schema dispatch. Each payload's own rendering lives
//! with its owner: [`payload`] holds the envelope, [`inspect`] the manifest
//! composition view, [`user`] the user-global config view.

use std::path::Path;

use crate::config::generated::{CONFIG_REFERENCE, CONFIG_SCHEMA};
use crate::config::request::ConfigRequest;
use crate::render_builtin_help_text;
use crate::BuiltinError;

mod inspect;
mod payload;
mod user;

use inspect::render_inspect_payload;
use payload::{render_config_payload, ConfigPayload};
use user::{
    render_user_get_payload, render_user_inspect_payload, render_user_path_payload,
    render_user_update_payload,
};

pub(super) fn render_config_request(
    request: ConfigRequest,
    target_root: &Path,
) -> Result<Option<String>, BuiltinError> {
    if request.user_path {
        return render_user_path_payload(request);
    }
    if let Some(key) = request.user_get {
        return render_user_get_payload(request, key);
    }
    if request.user_inspect {
        return render_user_inspect_payload(request);
    }
    if request.set_container_backend.is_some()
        || request.set_container_profile.is_some()
        || request.set_container_profile_disk_gib.is_some()
        || request.unset_container_backend
        || request.unset_container_profile
        || request.unset_container_profile_disk_gib
    {
        return render_user_update_payload(request);
    }
    if request.inspect {
        return render_inspect_payload(request, target_root);
    }
    if request.schema {
        return render_schema_payload(request);
    }
    render_reference_payload(request.output_json)
}

pub(super) fn render_config_help_payload(output_json: bool) -> Result<String, BuiltinError> {
    render_builtin_help_text("config", CONFIG_REFERENCE.to_owned(), output_json)
}

fn render_schema_payload(request: ConfigRequest) -> Result<Option<String>, BuiltinError> {
    render_config_payload(
        request.output_json,
        ConfigPayload::schema(CONFIG_SCHEMA.to_owned()),
    )
}

fn render_reference_payload(output_json: bool) -> Result<Option<String>, BuiltinError> {
    render_config_payload(
        output_json,
        ConfigPayload::reference(CONFIG_REFERENCE.to_owned()),
    )
}
