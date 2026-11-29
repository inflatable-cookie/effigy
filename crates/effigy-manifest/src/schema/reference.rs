//! Markdown key reference rendered from the document schema.
//!
//! One section per table shape, found breadth-first from the document root, so
//! a shape used in several places is described once and lists its paths.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Map, Value};

use super::{ALIAS_OF_KEY, DEFINITIONS_PREFIX};

const HEADER: &str = "# 086 - Manifest Key Reference

<!-- Generated from the serde manifest model. Do not edit by hand: change the
     Rust types, then run `effigy manifest:schema:write`. -->

Every key `effigy.toml` accepts, generated from the types the loader parses.
For patterns and examples, use the
[manifest cookbook](022-manifest-cookbook.md). Editors and validators can use
the [JSON Schema](../../crates/effigy-json-schema/schemas/effigy.manifest.schema.json).

The tables describe shape after includes and bundle defaults are composed.
Rules that span keys are enforced by the loader. `<name>` stands for a key you
choose and `[]` for a list item.
";

pub(super) fn render_reference(schema: &Value) -> String {
    Renderer::new(schema).render()
}

struct Renderer<'a> {
    root: &'a Value,
    /// Table shapes in discovery order, each with every path that uses it.
    order: Vec<String>,
    paths: BTreeMap<String, BTreeSet<String>>,
    queue: VecDeque<(String, String)>,
}

impl<'a> Renderer<'a> {
    fn new(root: &'a Value) -> Self {
        Self {
            root,
            order: Vec::new(),
            paths: BTreeMap::new(),
            queue: VecDeque::new(),
        }
    }

    fn render(mut self) -> String {
        let root = self.root;
        let mut out = HEADER.to_owned();
        out.push_str("\n## Top level\n\n");
        let top = self.table(root, "");
        out.push_str(&top);
        // A section is rendered when first reached. Its paths are only complete
        // after the walk, so bodies are held until then.
        let mut bodies = BTreeMap::new();
        while let Some((name, path)) = self.queue.pop_front() {
            let definition = definition(root, &name);
            let body = self.table(definition, &path);
            bodies.insert(name, body);
        }
        for name in &self.order {
            let paths = self.paths[name]
                .iter()
                .map(|path| format!("`{path}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("\n## {}\n\nAt {paths}.\n\n", heading(name)));
            if let Some(description) = description(definition(root, name)) {
                out.push_str(&format!("{description}\n\n"));
            }
            out.push_str(&bodies[name]);
        }
        out
    }

    /// The key table of one object, or of every variant of a tagged union.
    fn table(&mut self, schema: &'a Value, path: &str) -> String {
        let variants: Vec<&'a Value> = match schema.get("oneOf").and_then(Value::as_array) {
            Some(variants) => variants.iter().collect(),
            None => vec![schema],
        };
        let mut keys: BTreeMap<&'a str, Vec<&'a Value>> = BTreeMap::new();
        let mut required: BTreeMap<&str, usize> = BTreeMap::new();
        for variant in &variants {
            for (key, property) in properties(variant) {
                keys.entry(key).or_default().push(property);
            }
            for key in required_keys(variant) {
                *required.entry(key).or_default() += 1;
            }
        }

        let mut rows = Vec::new();
        for (key, shapes) in &keys {
            let property = shapes[0];
            if property == &Value::Bool(false) || property.get(ALIAS_OF_KEY).is_some() {
                continue;
            }
            let child = join(path, key);
            let mut kinds = Vec::new();
            for shape in shapes {
                let kind = self.kind(shape, &child, &mut BTreeSet::new());
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            let mut notes = Vec::new();
            if property.get("deprecated") == Some(&Value::Bool(true)) {
                notes.push("Retired.".to_owned());
            }
            if let Some(text) = description(property) {
                notes.push(text);
            }
            if let Some(default) = scalar_default(property) {
                notes.push(format!("Default `{default}`."));
            }
            let aliases: Vec<String> = keys
                .iter()
                .filter(|(_, shapes)| {
                    shapes[0].get(ALIAS_OF_KEY).and_then(Value::as_str) == Some(*key)
                })
                .map(|(alias, _)| format!("`{alias}`"))
                .collect();
            if !aliases.is_empty() {
                notes.push(format!("Also accepts {}.", aliases.join(", ")));
            }
            let name = if required.get(key) == Some(&variants.len()) {
                format!("`{key}` (required)")
            } else {
                format!("`{key}`")
            };
            rows.push(format!(
                "| {name} | {} | {} |",
                kinds.join(" or "),
                notes.join(" ")
            ));
        }

        // Keys the author names, beside any fixed keys above.
        for variant in &variants {
            match variant.get("additionalProperties") {
                Some(Value::Bool(false)) | None => {}
                Some(Value::Bool(true)) => {
                    rows.push(
                        "| `<name>` | any value | Further keys are passed through. |".to_owned(),
                    );
                }
                Some(values) => {
                    let child = join(path, "<name>");
                    let kind = self.kind(values, &child, &mut BTreeSet::new());
                    rows.push(format!("| `<name>` | {kind} | |"));
                }
            }
        }
        rows.dedup();

        format!(
            "| Key | Value | Notes |\n| --- | --- | --- |\n{}\n",
            rows.join("\n")
        )
    }

    /// A short phrase for one value shape, queueing any table it reaches.
    fn kind(&mut self, schema: &'a Value, path: &str, seen: &mut BTreeSet<String>) -> String {
        if let Some(name) = reference_name(schema) {
            let definition = definition(self.root, name);
            if is_table(definition) {
                self.discover(name, path);
                return format!("table ([{}](#{}))", heading(name), anchor(name));
            }
            if !seen.insert(name.to_owned()) {
                return heading(name);
            }
            let kind = self.kind(definition, path, seen);
            seen.remove(name);
            return kind;
        }
        if let Some(value) = schema.get("const") {
            return format!("`{value}`");
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array) {
            return one_of(values.iter().map(|value| format!("`{value}`")));
        }
        for union in ["anyOf", "oneOf"] {
            if let Some(variants) = schema.get(union).and_then(Value::as_array) {
                let kinds: Vec<String> = variants
                    .iter()
                    .map(|variant| self.kind(variant, path, seen))
                    .collect();
                return one_of(kinds.into_iter());
            }
        }
        match schema.get("type").and_then(Value::as_str) {
            Some("array") => {
                let item_path = format!("{path}[]");
                match schema.get("items") {
                    Some(items) => {
                        format!("list of {}", grouped(self.kind(items, &item_path, seen)))
                    }
                    None => "list".to_owned(),
                }
            }
            Some("object") => match schema.get("additionalProperties") {
                Some(values @ Value::Object(_)) => {
                    let child = join(path, "<name>");
                    format!("table of {}", grouped(self.kind(values, &child, seen)))
                }
                _ => "table".to_owned(),
            },
            Some(scalar) => scalar.to_owned(),
            None => "any value".to_owned(),
        }
    }

    fn discover(&mut self, name: &str, path: &str) {
        let known = self.paths.contains_key(name);
        self.paths
            .entry(name.to_owned())
            .or_default()
            .insert(path.to_owned());
        if !known {
            self.order.push(name.to_owned());
            self.queue.push_back((name.to_owned(), path.to_owned()));
        }
    }
}

fn definition<'a>(root: &'a Value, name: &str) -> &'a Value {
    &root["$defs"][name]
}

fn reference_name(schema: &Value) -> Option<&str> {
    schema
        .get("$ref")?
        .as_str()?
        .strip_prefix(DEFINITIONS_PREFIX)
}

/// A shape that gets its own section: named keys, or a union that is only ever
/// such tables.
fn is_table(schema: &Value) -> bool {
    if schema.get("properties").is_some() {
        return true;
    }
    schema
        .get("oneOf")
        .and_then(Value::as_array)
        .is_some_and(|variants| {
            variants
                .iter()
                .all(|variant| variant.get("properties").is_some())
        })
}

/// Keys a table requires, naming an aliased one by its canonical spelling.
fn required_keys(schema: &Value) -> impl Iterator<Item = &str> {
    let plain = schema.get("required").and_then(Value::as_array);
    let aliased = schema
        .get("allOf")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|choice| choice.pointer("/anyOf/0/required/0"));
    plain
        .into_iter()
        .flatten()
        .chain(aliased)
        .filter_map(Value::as_str)
}

fn properties(schema: &Value) -> impl Iterator<Item = (&str, &Value)> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(Map::iter)
        .into_iter()
        .flatten()
        .map(|(key, property)| (key.as_str(), property))
}

fn heading(name: &str) -> String {
    name.strip_prefix("Manifest").unwrap_or(name).to_owned()
}

fn anchor(name: &str) -> String {
    heading(name).to_ascii_lowercase()
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// Keep a choice inside "list of" or "table of" from reading as a sibling of it.
fn grouped(kind: String) -> String {
    if kind.contains(" or ") {
        format!("({kind})")
    } else {
        kind
    }
}

fn one_of(kinds: impl Iterator<Item = String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for kind in kinds {
        if !unique.contains(&kind) {
            unique.push(kind);
        }
    }
    unique.join(" or ")
}

fn scalar_default(property: &Value) -> Option<&Value> {
    property
        .get("default")
        .filter(|value| value.is_boolean() || value.is_number() || value.is_string())
}

/// The first paragraph of a schema description on one line, safe in a table.
fn description(schema: &Value) -> Option<String> {
    let text = schema.get("description")?.as_str()?;
    let paragraph = text
        .split("\n\n")
        .next()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // Rustdoc links mean nothing to a manifest author.
    let plain = paragraph.replace("[`", "`").replace("`]", "`");
    (!plain.is_empty()).then(|| plain.replace('|', "\\|"))
}
