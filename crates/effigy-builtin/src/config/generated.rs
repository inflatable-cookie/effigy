//! The generated config reference and JSON Schema embedded in the binary.

/// The generated key reference, embedded so `effigy config` works offline and
/// outside an Effigy checkout.
pub(super) const CONFIG_REFERENCE: &str =
    include_str!("../../../../docs/guides/086-manifest-key-reference.md");

/// The generated `effigy.toml` JSON Schema printed by `effigy config --schema`.
pub(super) const CONFIG_SCHEMA: &str = effigy_json_schema::PROJECT_MANIFEST_SCHEMA;

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_reference_and_schema_match_the_manifest_model() {
        let schema = effigy_manifest::schema::project_manifest_schema();
        assert_eq!(
            super::CONFIG_SCHEMA,
            format!("{schema:#}\n"),
            "the embedded JSON Schema differs from what the manifest types generate; run `effigy manifest:schema:write`"
        );
        assert_eq!(
            super::CONFIG_REFERENCE,
            effigy_manifest::schema::render_reference(&schema),
            "the embedded reference differs from what the manifest types generate; run `effigy manifest:schema:write`"
        );
    }
}
