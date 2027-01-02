//! The `effigy.toml` schema, generated from the serde manifest model.
//!
//! [`TaskManifest`] and the types under it are the one source of truth. Each
//! derives `JsonSchema` from the same serde attributes the loader reads, and
//! the few hand-written deserializers point the derive at the shape they parse.
//! This module adds what the derive cannot see (the composition-only
//! `[manifest]` section, serde aliases and the retired keys that still load),
//! then renders the two committed artifacts: the JSON Schema that
//! `effigy-json-schema` publishes and the key reference in the guides.
//!
//! The schema describes shape only. Rules that span keys, such as "exactly one
//! of `rev` and `rev_file`", stay with the loader.

use std::sync::OnceLock;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde_json::{json, Map, Value};

use crate::manifest_section::ManifestSectionConfig;
use crate::retired_sections::{
    RETIRED_CATALOG_KEY, RETIRED_DOCS_POLICY_KEY, RETIRED_SCAN_SECTIONS,
};
use crate::{TaskManifest, RETIRED_MANIFEST_TOP_LEVEL_KEYS};

mod artifacts;
mod reference;
#[cfg(test)]
mod tests;

pub use artifacts::{
    drifted_artifacts, write_artifacts, ManifestArtifact, REFERENCE_ARTIFACT_PATH,
    SCHEMA_ARTIFACT_PATH,
};
pub use reference::render_reference;

/// Implement `JsonSchema` for a type with a hand-written deserializer by naming
/// the shape that deserializer reads.
macro_rules! schema_from_shape {
    ($model:ident, $shape:ty) => {
        impl schemars::JsonSchema for $model {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($model).into()
            }

            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                <$shape as schemars::JsonSchema>::json_schema(generator)
            }
        }
    };
}
pub(crate) use schema_from_shape;

/// Field-level `schemars(extend(..))` key naming a field's serde aliases.
const ALIASES_KEY: &str = "x-effigy-aliases";
/// Marks a generated alias property with the canonical key it stands for.
const ALIAS_OF_KEY: &str = "x-effigy-alias-of";
const DEFINITIONS_PREFIX: &str = "#/$defs/";

/// The JSON Schema (Draft 2020-12) of one `effigy.toml` document.
pub fn project_manifest_schema() -> Value {
    schema_of::<TaskManifest>()
}

/// Whether a top-level key belongs to the manifest document.
pub(crate) fn is_manifest_top_level_key(key: &str) -> bool {
    static KEYS: OnceLock<Vec<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        project_manifest_schema()["properties"]
            .as_object()
            .map(|properties| properties.keys().cloned().collect())
            .unwrap_or_default()
    })
    .iter()
    .any(|known| known == key)
}

/// Build the document schema around `Model`. Production always passes
/// [`TaskManifest`]; the drift tests pass a model with one extra field.
fn schema_of<Model: JsonSchema>() -> Value {
    let mut generator = schemars::generate::SchemaSettings::draft2020_12().into_generator();
    let section = generator
        .subschema_for::<ManifestSectionConfig>()
        .to_value();
    let mut schema = generator.into_root_schema_for::<Model>().to_value();

    add_composition_section(&mut schema, section);
    add_retired_keys(&mut schema);
    visit(&mut schema, &mut |object| {
        expand_aliases(object);
        drop_null(object);
    });
    if let Some(root) = schema.as_object_mut() {
        root.insert("title".to_owned(), json!("effigy.toml"));
        root.insert(
            "description".to_owned(),
            json!("An Effigy project manifest after includes and bundle defaults are composed. A fragment on its own may omit keys that this schema requires."),
        );
    }
    sorted(schema)
}

fn add_composition_section(schema: &mut Value, mut section: Value) {
    section["description"] = json!("Composition: other files to include and version bounds.");
    if let Some(properties) = properties_mut(schema) {
        properties.insert("manifest".to_owned(), section);
    }
}

/// Keys for features v0.15 removed that still load for one release.
fn add_retired_keys(schema: &mut Value) {
    let ignored = |description: &str| json!({ "deprecated": true, "description": description });
    if let Some(properties) = properties_mut(schema) {
        for key in RETIRED_MANIFEST_TOP_LEVEL_KEYS {
            properties.insert(
                (*key).to_owned(),
                ignored("Removed in v0.15. Loads and is ignored."),
            );
        }
    }
    if let Some(properties) = schema
        .pointer_mut("/$defs/ManifestCatalog/properties")
        .and_then(Value::as_object_mut)
    {
        properties.insert(
            RETIRED_CATALOG_KEY.to_owned(),
            ignored("Removed in v0.15. Loads and is ignored."),
        );
    }
    if let Some(properties) = schema
        .pointer_mut("/$defs/ManifestDocsPolicyConfig/properties")
        .and_then(Value::as_object_mut)
    {
        properties.insert(
            RETIRED_DOCS_POLICY_KEY.to_owned(),
            ignored("Removed in v0.16. Loads and is ignored."),
        );
    }
    if let Some(properties) = schema
        .pointer_mut("/$defs/ManifestScanConfig/properties")
        .and_then(Value::as_object_mut)
    {
        for (key, statement) in RETIRED_SCAN_SECTIONS {
            properties.insert((*key).to_owned(), ignored(statement));
        }
    }
}

/// Give every serde alias its own property, so a closed object accepts the
/// spellings the loader accepts. A required key is satisfied by any spelling.
fn expand_aliases(object: &mut Map<String, Value>) {
    let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let mut additions = Vec::new();
    let mut spellings = Vec::new();
    for (name, property) in properties.iter_mut() {
        let Some(Value::Array(aliases)) = property
            .as_object_mut()
            .and_then(|property| property.remove(ALIASES_KEY))
        else {
            continue;
        };
        let mut names = vec![name.clone()];
        for alias in aliases.iter().filter_map(Value::as_str) {
            let mut copy = property.clone();
            copy[ALIAS_OF_KEY] = json!(name);
            additions.push((alias.to_owned(), copy));
            names.push(alias.to_owned());
        }
        spellings.push(names);
    }
    properties.extend(additions);

    let Some(required) = object.get_mut("required").and_then(Value::as_array_mut) else {
        return;
    };
    let mut either = Vec::new();
    for names in spellings {
        let Some(at) = required.iter().position(|key| *key == names[0]) else {
            continue;
        };
        required.remove(at);
        let choices: Vec<Value> = names
            .iter()
            .map(|name| json!({ "required": [name] }))
            .collect();
        either.push(json!({ "anyOf": choices }));
    }
    if !either.is_empty() {
        object.insert("allOf".to_owned(), Value::Array(either));
    }
}

/// TOML has no null: an optional key is simply absent.
fn drop_null(object: &mut Map<String, Value>) {
    if object.get("default") == Some(&Value::Null) {
        object.remove("default");
    }
    if let Some(Value::Array(types)) = object.get_mut("type") {
        types.retain(|kind| kind != "null");
        if let [only] = types.as_slice() {
            let only = only.clone();
            object.insert("type".to_owned(), only);
        }
    }
    if let Some(Value::Array(values)) = object.get_mut("enum") {
        values.retain(|value| !value.is_null());
    }
    let Some(Value::Array(variants)) = object.get_mut("anyOf") else {
        return;
    };
    variants.retain(|variant| variant != &json!({ "type": "null" }));
    if let [Value::Object(only)] = variants.as_slice() {
        let only = only.clone();
        object.remove("anyOf");
        // Keywords written beside the `anyOf`, such as a field's own
        // description, win over the referenced shape's.
        for (key, value) in only {
            object.entry(key).or_insert(value);
        }
    }
}

/// Apply `change` to every schema object, following applicator keywords only so
/// that a property named like a keyword is never mistaken for one.
fn visit(schema: &mut Value, change: &mut dyn FnMut(&mut Map<String, Value>)) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    change(object);
    for (key, child) in object.iter_mut() {
        match key.as_str() {
            "properties" | "$defs" => {
                if let Some(named) = child.as_object_mut() {
                    named.values_mut().for_each(|child| visit(child, change));
                }
            }
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                if let Some(list) = child.as_array_mut() {
                    list.iter_mut().for_each(|child| visit(child, change));
                }
            }
            "items" | "additionalProperties" => visit(child, change),
            _ => {}
        }
    }
}

/// Key order must not depend on whether another crate in the build enables
/// `serde_json/preserve_order`.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(String, Value)> = object.into_iter().collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sorted(value)))
                    .collect(),
            )
        }
        Value::Array(values) => Value::Array(values.into_iter().map(sorted).collect()),
        other => other,
    }
}

fn properties_mut(schema: &mut Value) -> Option<&mut Map<String, Value>> {
    schema.get_mut("properties").and_then(Value::as_object_mut)
}

/// Add one property to every table variant of a tagged union.
pub(crate) fn add_property_to_variants(schema: &mut Schema, name: &str, property: Value) {
    let Some(Value::Array(variants)) = schema.ensure_object().get_mut("oneOf") else {
        return;
    };
    for variant in variants {
        if let Some(properties) = properties_mut(variant) {
            properties.insert(name.to_owned(), property.clone());
        }
    }
}

/// Point each `anyOf` branch that references a closed table lacking `extra` at
/// a copy of that table which allows it. The shared definition stays as it is
/// for the places that do not allow those keys.
pub(crate) fn add_properties_to_closed_variants(
    schema: &mut Schema,
    generator: &mut SchemaGenerator,
    extra: &[(&str, Value)],
) {
    let Some(Value::Array(variants)) = schema.ensure_object().get_mut("anyOf") else {
        return;
    };
    for variant in variants {
        let Some(name) = variant
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| reference.strip_prefix(DEFINITIONS_PREFIX))
            .map(str::to_owned)
        else {
            continue;
        };
        let Some(mut definition) = generator.definitions().get(&name).cloned() else {
            continue;
        };
        if definition.get("additionalProperties") != Some(&Value::Bool(false)) {
            continue;
        }
        let Some(properties) = properties_mut(&mut definition) else {
            continue;
        };
        if extra.iter().all(|(key, _)| properties.contains_key(*key)) {
            continue;
        }
        for (key, property) in extra {
            properties
                .entry((*key).to_owned())
                .or_insert_with(|| property.clone());
        }
        let copy = format!("{name}Shorthand");
        *variant = json!({ "$ref": format!("{DEFINITIONS_PREFIX}{copy}") });
        generator.definitions_mut().insert(copy, definition);
    }
}

/// `[bundle]` is open to bundle-defined inputs, so the two removed keys have to
/// be refused by name.
pub(crate) fn reject_legacy_bundle_keys(schema: &mut Schema) {
    let object = schema.ensure_object();
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        properties.insert("name".to_owned(), Value::Bool(false));
        properties.insert("base_path".to_owned(), Value::Bool(false));
    }
}
