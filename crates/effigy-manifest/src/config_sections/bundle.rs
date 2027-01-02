use std::collections::BTreeMap;

#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
/// Bundle source selection: a repo-local path, Git repository, or OCI artifact.
pub enum ManifestBundleBase {
    /// Repo-local bundle directory; requires `dir`.
    Path {
        /// Repository-relative directory containing `bundle.toml` and its `effigy.toml` defaults template.
        dir: String,
    },
    /// Git-hosted bundle repository; requires `url`, with optional `ref` and `rev`.
    Git {
        /// Git URL of the bundle repository.
        url: String,
        /// Branch, tag, or ref name to select; defaults to the bundle repository's default branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        r#ref: Option<String>,
        /// Exact commit revision to pin.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
    },
    /// OCI-hosted bundle artifact; requires an OCI artifact `url`.
    Oci {
        /// OCI artifact reference of the bundle.
        url: String,
    },
}

/// How Prepare paths treat a pin that is behind its declaration or its upstream: auto (default) or manual. `Auto` refreshes on `dev`, `bootstrap` and `container up`; `Manual` restores the strict rule where only `effigy bundle sync` moves selected bytes.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ManifestSourceUpdate {
    #[default]
    Auto,
    Manual,
}

impl ManifestSourceUpdate {
    pub fn is_manual(self) -> bool {
        matches!(self, Self::Manual)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ManifestBundleConfig {
    pub base: Option<ManifestBundleBase>,
    pub update: ManifestSourceUpdate,
    pub inputs: BTreeMap<String, toml::Value>,
}

/// One `[catalog.sources.<name>]` table: the typed source plus its own update
/// policy, so a project can keep one catalog source on explicit sync only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestCatalogSourceConfig {
    pub base: ManifestBundleBase,
    pub update: ManifestSourceUpdate,
}

/// The schema mirrors the deserializer below: one [`ManifestBundleBase`] table
/// that may also carry `update`.
impl schemars::JsonSchema for ManifestCatalogSourceConfig {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ManifestCatalogSourceConfig".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let mut schema = ManifestBundleBase::json_schema(generator);
        let mut update = generator.subschema_for::<ManifestSourceUpdate>().to_value();
        if let Some(object) = update.as_object_mut() {
            object.insert(
                "description".to_owned(),
                serde_json::json!(
                    "How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual."
                ),
            );
        }
        crate::schema::add_property_to_variants(&mut schema, "update", update);
        schema
    }
}

impl serde::Serialize for ManifestCatalogSourceConfig {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let value = toml::Value::try_from(&self.base).map_err(serde::ser::Error::custom)?;
        let toml::Value::Table(table) = value else {
            return Err(serde::ser::Error::custom(
                "a source declaration serializes as a table",
            ));
        };
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in table {
            map.serialize_entry(&key, &value)?;
        }
        map.serialize_entry("update", &self.update)?;
        map.end()
    }
}

impl<'de> serde::Deserialize<'de> for ManifestCatalogSourceConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut table = <toml::Table>::deserialize(deserializer)?;
        let update = match table.remove("update") {
            Some(value) => value
                .try_into::<ManifestSourceUpdate>()
                .map_err(serde::de::Error::custom)?,
            None => ManifestSourceUpdate::default(),
        };
        let base: ManifestBundleBase = toml::Value::Table(table)
            .try_into()
            .map_err(serde::de::Error::custom)?;
        Ok(Self { base, update })
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
enum ManifestBundleBaseRepr {
    Typed(ManifestBundleBaseTable),
    LegacyString(String),
}

/// Bundle source selection: a repo-local path, Git repository, or OCI artifact.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
#[schemars(rename = "ManifestBundleBase")]
enum ManifestBundleBaseTable {
    /// Repo-local bundle directory; requires `dir`.
    Path {
        /// Repository-relative directory containing `bundle.toml` and its `effigy.toml` defaults template.
        dir: String,
    },
    /// Git-hosted bundle repository; requires `url`, with optional `ref` and `rev`.
    Git {
        /// Git URL of the bundle repository.
        url: String,
        /// Branch, tag, or ref name to select; defaults to the bundle repository's default branch.
        #[serde(default)]
        r#ref: Option<String>,
        /// Exact commit revision to pin.
        #[serde(default)]
        rev: Option<String>,
    },
    /// OCI-hosted bundle artifact; requires an OCI artifact `url`.
    Oci {
        /// OCI artifact reference of the bundle.
        url: String,
    },
}

/// Optional top-level bundle resolver for repo-local, git-hosted, or OCI-hosted manifest presets;
/// bundle-defined inputs depend on the selected preset.
#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[schemars(transform = crate::schema::reject_legacy_bundle_keys)]
struct ManifestBundleConfigRepr {
    /// Where the bundle comes from: a path, git, or oci base.
    #[serde(default)]
    #[schemars(with = "Option<ManifestBundleBaseTable>")]
    base: Option<ManifestBundleBaseRepr>,
    /// How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual.
    #[serde(default)]
    update: Option<ManifestSourceUpdate>,
    #[serde(default)]
    #[schemars(skip)]
    name: Option<String>,
    #[serde(default)]
    #[schemars(skip)]
    base_path: Option<String>,
    /// Every other key is an input the selected bundle declares.
    #[serde(flatten)]
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    inputs: BTreeMap<String, toml::Value>,
}

crate::schema::schema_from_shape!(ManifestBundleConfig, ManifestBundleConfigRepr);

impl From<ManifestBundleBaseRepr> for ManifestBundleBase {
    fn from(value: ManifestBundleBaseRepr) -> Self {
        match value {
            ManifestBundleBaseRepr::LegacyString(_) => {
                unreachable!("legacy string rejected earlier")
            }
            ManifestBundleBaseRepr::Typed(table) => match table {
                ManifestBundleBaseTable::Path { dir } => Self::Path { dir },
                ManifestBundleBaseTable::Git { url, r#ref, rev } => Self::Git { url, r#ref, rev },
                ManifestBundleBaseTable::Oci { url } => Self::Oci { url },
            },
        }
    }
}

impl<'de> serde::Deserialize<'de> for ManifestBundleConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let repr = ManifestBundleConfigRepr::deserialize(deserializer)?;
        if repr.base_path.is_some() {
            return Err(serde::de::Error::custom(
                "`[bundle].base_path` has been removed. Use `base = { type = \"path\", dir = \"...\" }` instead.",
            ));
        }
        if repr.name.is_some() {
            return Err(serde::de::Error::custom(
                "legacy `[bundle].name` has been removed. Use `base = { type = \"path\" | \"git\" | \"oci\", ... }` instead.",
            ));
        }

        let base = match repr.base {
            Some(ManifestBundleBaseRepr::LegacyString(value)) => {
                return Err(serde::de::Error::custom(format!(
                    "string `[bundle].base` value `{value}` has been removed. Use `base = {{ type = \"path\" | \"git\" | \"oci\", ... }}` instead."
                )));
            }
            Some(base) => Some(base.into()),
            None => None,
        };

        Ok(Self {
            base,
            update: repr.update.unwrap_or_default(),
            inputs: repr.inputs,
        })
    }
}
