//! TypeScript types for `demi-bridge` (`bridge/src/protocol.ts`), generated
//! from the exported JSON Schema ([`crate::schema::json`]), which holds only
//! the methods and notifications the bridge uses and the types they reach.
//!
//! The generator covers exactly the JSON Schema subset schemars emits for
//! this crate: `$ref`/`$defs`, objects with required and optional
//! properties, `additionalProperties` maps, `const`/`enum` literals,
//! `oneOf`/`anyOf`/`allOf`, arrays and nullable `type` lists. A `$ref` beside
//! other keywords (an internally tagged enum variant) becomes an
//! intersection. Validation-only keywords (`format`, `minimum`, `not`, ...)
//! are dropped; any other keyword panics, so a schemars change can't
//! silently produce wrong types. Regenerate with
//! `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen`.

use serde_json::{Map, Value};

/// `bridge/src/protocol.ts` for the current schema.
pub fn typescript() -> String {
    from_schema(&crate::schema::value())
}

/// Emits one exported type per `$defs` entry, in schema order.
pub fn from_schema(schema: &Value) -> String {
    let mut out = String::from(
        "// Generated from schema/demi-protocol.schema.json by demi-protocol's `ts`\n\
         // module. Do not edit; regenerate with\n\
         // `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen`.\n\n",
    );
    out.push_str(&format!(
        "export const PROTOCOL_VERSION = {};\n\
         /** Wait default and ceiling, in milliseconds. */\n\
         export const MAX_WAIT_MS = {};\n\
         /** Read-only Send readiness wait default and ceiling, in milliseconds. */\n\
         export const DEFAULT_SEND_READY_MS = {};\n\
         export const MAX_SEND_READY_MS = {};\n\
         /** Definite refusal at the live agent Send compaction gate. */\n\
         export const SEND_BLOCKED_BY_COMPACTION = {};\n\
         /** Result display cap, in UTF-8 bytes (not characters). */\n\
         export const RESULT_TEXT_CAP = {};\n",
        crate::PROTOCOL_VERSION,
        crate::delivery::MAX_WAIT_MS,
        crate::daemon::DEFAULT_SEND_READY_MS,
        crate::daemon::MAX_SEND_READY_MS,
        crate::daemon::RpcError::SEND_BLOCKED_BY_COMPACTION,
        crate::delivery::RESULT_TEXT_CAP
    ));
    let emit = Emitter(schema["$defs"].as_object().expect("schema has $defs"));
    // The root is not itself exported, but check its schema too.
    let root = schema
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "$schema" | "$defs" | "x-daemon-methods"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    emit.project(&Value::Object(root), 0);
    for (name, node) in emit.0 {
        out.push('\n');
        doc(&mut out, node, 0);
        let (form, ty) = emit.project(node, 0);
        if form == Form::Object {
            out.push_str(&format!("export interface {name} {ty}\n"));
        } else {
            let gap = if ty.starts_with('\n') { "" } else { " " };
            out.push_str(&format!("export type {name} ={gap}{ty};\n"));
        }
    }
    if let Some(methods) = schema.get("x-daemon-methods") {
        let methods = methods.as_object().expect("method catalogue object");
        out.push_str("\n/** Daemon methods the bridge calls (`schema::BRIDGE_METHODS`). */\nexport const method = {\n");
        for (wire, entry) in methods {
            out.push_str(&format!(
                "  {}: {},\n",
                entry["constant"].as_str().unwrap(),
                json_string(wire)
            ));
        }
        out.push_str("} as const;\n\n/** Shared tolerant-reader types; result fields are not serialization-exact. */\nexport interface Methods {\n");
        for (wire, entry) in methods {
            out.push_str(&format!(
                "  {}: {{ params: {}; result: {} }};\n",
                json_string(wire),
                emit.project(&entry["params"], 1).1,
                emit.project(&entry["result"], 1).1
            ));
        }
        out.push_str(
            r#"}

export type Method = keyof Methods;
export type MethodParams<M extends Method> = Methods[M]["params"];
export type MethodResult<M extends Method> = Methods[M]["result"];

// Params are optional only for methods whose params are all optional.
export type CallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>] : [params: MethodParams<M>];
export type IsolatedCallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>, signal?: AbortSignal]
  : [params: MethodParams<M>, signal?: AbortSignal];
"#,
        );
    }
    if let Some(branches) = schema["$defs"]["Notification"]["oneOf"].as_array() {
        out.push_str("\n/** Notifications the bridge handles (`schema::BRIDGE_NOTIFICATIONS`). */\nexport const notification = {\n");
        for branch in branches {
            let wire = branch["properties"]["method"]["const"]
                .as_str()
                .expect("notification method");
            out.push_str(&format!(
                "  {}: {},\n",
                wire.replace('.', "_").to_ascii_uppercase(),
                json_string(wire)
            ));
        }
        out.push_str("} as const;\n");
    }
    out
}

fn json_string(s: &str) -> String {
    Value::String(s.into()).to_string()
}

/// Only the outer syntax matters once a child is emitted: objects can be
/// interfaces, and a union needs parentheses as an intersection operand.
#[derive(PartialEq)]
enum Form {
    Object,
    Union,
    Intersection,
    Other,
}
type Rendered = (Form, String);

fn combine(mut parts: Vec<Rendered>, form: Form) -> Rendered {
    let union = form == Form::Union;
    match parts.len() {
        0 => return (Form::Other, if union { "never" } else { "unknown" }.into()),
        1 => return parts.pop().unwrap(),
        _ => {}
    }
    let text = parts
        .into_iter()
        .map(|(form, ty)| {
            if !union && form == Form::Union {
                format!("({ty})")
            } else {
                ty
            }
        })
        .collect::<Vec<_>>()
        .join(if union { " | " } else { " & " });
    (form, text)
}

struct Emitter<'a>(&'a Map<String, Value>);

impl Emitter<'_> {
    fn project(&self, node: &Value, indent: usize) -> Rendered {
        if let Some(b) = node.as_bool() {
            return (Form::Other, if b { "unknown" } else { "never" }.into());
        }
        let obj = node
            .as_object()
            .expect("expected a schema object or boolean");
        for key in obj.keys() {
            match key.as_str() {
                "$ref"
                | "type"
                | "enum"
                | "const"
                | "properties"
                | "required"
                | "additionalProperties"
                | "items"
                | "oneOf"
                | "anyOf"
                | "allOf"
                | "not"
                | "unevaluatedProperties"
                | "description"
                | "title"
                | "default"
                | "format"
                | "minimum"
                | "maximum"
                | "minLength"
                | "maxLength"
                | "minItems"
                | "maxItems"
                | "discriminator"
                | "x-side"
                | "x-method"
                | "x-deserialize-default-on-error"
                | "x-deserialize-skip-invalid-items" => {}
                _ => panic!("unsupported JSON Schema keyword `{key}` in {node}"),
            }
        }
        // These constrain validation, not the emitted type. Still reject
        // unknown schema vocabulary inside either constraint.
        for key in ["not", "unevaluatedProperties"] {
            if let Some(child) = obj.get(key) {
                self.project(child, indent + 1);
            }
        }
        // Don't let an unfamiliar combination bypass a nested schema (e.g.
        // `items` alongside a string enum) and silently accept its keywords.
        for (key, expected) in [
            ("properties", "object"),
            ("additionalProperties", "object"),
            ("items", "array"),
        ] {
            if obj.contains_key(key) {
                let applicable = match obj.get("type") {
                    None => expected == "object",
                    Some(Value::Array(ts)) => ts.iter().any(|t| t == expected),
                    Some(t) => t == expected,
                };
                assert!(
                    applicable && !obj.contains_key("const") && !obj.contains_key("enum"),
                    "unsupported {key} combination in {node}"
                );
            }
        }
        let mut parts = Vec::new();
        if let Some(c) = obj.get("const") {
            parts.push((Form::Other, c.to_string()));
        } else if let Some(e) = obj.get("enum") {
            let values = e
                .as_array()
                .expect("enum array")
                .iter()
                .map(|v| (Form::Other, v.to_string()))
                .collect();
            parts.push(combine(values, Form::Union));
        } else if let Some(t) = obj.get("type") {
            let types = t.as_array().map_or(std::slice::from_ref(t), Vec::as_slice);
            // Don't intersect a bare `type: object` annotation with a
            // more specific object supplied by a reference or combinator.
            let restated = types.len() == 1
                && !obj.contains_key("properties")
                && !obj.contains_key("additionalProperties")
                && ["$ref", "oneOf", "anyOf", "allOf"]
                    .iter()
                    .any(|k| obj.contains_key(*k));
            let mut alts = Vec::new();
            for t in types {
                alts.push(match t.as_str().expect("type name") {
                    "object" if restated => continue,
                    "object" => self.object(node, indent),
                    "array" => {
                        let (form, item) = obj.get("items").map_or_else(
                            || (Form::Other, "unknown".into()),
                            |v| self.project(v, indent + 1),
                        );
                        let array = match form {
                            Form::Union | Form::Intersection => format!("({item})[]"),
                            _ => format!("{item}[]"),
                        };
                        (Form::Other, array)
                    }
                    "integer" | "number" => (Form::Other, "number".into()),
                    t @ ("string" | "boolean" | "null") => (Form::Other, t.into()),
                    other => panic!("unexpected type {other}"),
                });
            }
            if !alts.is_empty() {
                parts.push(combine(alts, Form::Union));
            }
        } else if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
            parts.push(self.object(node, indent));
        }
        if let Some(r) = obj.get("$ref") {
            let name = r
                .as_str()
                .and_then(|s| s.strip_prefix("#/$defs/"))
                .expect("local $ref");
            assert!(self.0.contains_key(name), "unresolved $ref {name}");
            parts.push((Form::Other, name.to_owned()));
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(branches) = obj.get(key) {
                let branches = branches.as_array().expect("schema branches");
                let mut members = Vec::new();
                let mut lines = String::new();
                for branch in branches {
                    let member = self.project(branch, indent + 1);
                    if indent == 0 && key != "allOf" {
                        lines.push('\n');
                        doc(&mut lines, branch, 1);
                        lines.push_str("  | ");
                        lines.push_str(&member.1);
                    } else {
                        members.push(member);
                    }
                }
                if lines.is_empty() {
                    parts.push(combine(
                        members,
                        if key == "allOf" {
                            Form::Intersection
                        } else {
                            Form::Union
                        },
                    ));
                } else {
                    parts.push((Form::Union, lines));
                }
            }
        }
        combine(parts, Form::Intersection)
    }

    fn object(&self, node: &Value, indent: usize) -> Rendered {
        let props = node
            .get("properties")
            .map(|v| v.as_object().expect("properties object"));
        let additional = node.get("additionalProperties");
        let Some(props) = props.filter(|p| !p.is_empty()) else {
            let item =
                additional.map_or_else(|| "unknown".into(), |v| self.project(v, indent + 1).1);
            return (Form::Object, format!("{{ [key: string]: {item} }}"));
        };
        let pad = "  ".repeat(indent + 1);
        let required = node
            .get("required")
            .map(|v| v.as_array().expect("required array"));
        let mut s = String::from("{\n");
        for (name, child) in props {
            doc(&mut s, child, indent + 1);
            let opt =
                if required.is_some_and(|r| r.iter().any(|v| v.as_str() == Some(name.as_str()))) {
                    ""
                } else {
                    "?"
                };
            let ty = self.project(child, indent + 1).1;
            s.push_str(&format!("{pad}{}{opt}: {ty};\n", prop_name(name)));
        }
        if let Some(index) = additional.filter(|v| v.as_bool() != Some(false)) {
            let ty = self.project(index, indent + 1).1;
            s.push_str(&format!("{pad}[key: string]: {ty};\n"));
        }
        s.push_str(&"  ".repeat(indent));
        s.push('}');
        (Form::Object, s)
    }
}

fn prop_name(name: &str) -> String {
    let ident = name.chars().enumerate().all(|(i, c)| {
        c == '_' || c == '$' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
    });
    if ident && !name.is_empty() {
        name.to_owned()
    } else {
        Value::String(name.to_owned()).to_string()
    }
}

fn doc(out: &mut String, node: &Value, indent: usize) {
    let Some(text) = node.get("description").and_then(Value::as_str) else {
        return;
    };
    let pad = "  ".repeat(indent);
    let text = text.replace("*/", "*\\/");
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() == 1 {
        out.push_str(&format!("{pad}/** {} */\n", lines[0]));
        return;
    }
    out.push_str(&format!("{pad}/**\n"));
    for line in lines {
        if line.is_empty() {
            out.push_str(&format!("{pad} *\n"));
        } else {
            out.push_str(&format!("{pad} * {line}\n"));
        }
    }
    out.push_str(&format!("{pad} */\n"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ts(defs: Value) -> String {
        let out = from_schema(&json!({ "$defs": defs }));
        let start = out
            .find("\nexport type")
            .or_else(|| out.find("\nexport interface"));
        out[start.expect("a definition") + 1..].to_owned()
    }

    #[test]
    fn objects_unions_maps_and_nullables() {
        assert_eq!(
            ts(json!({"A": {"type": "object", "properties": {
                "x": {"type": "string"},
                "y-z": {"type": ["integer", "null"]},
                "m": {"type": "object", "additionalProperties": {"$ref": "#/$defs/A"}},
                "l": {"type": "array", "items": {"anyOf": [{"$ref": "#/$defs/A"}, {"type": "null"}]}}
            }, "required": ["x", "m"]}})),
            "export interface A {\n  x: string;\n  \"y-z\"?: number | null;\n  \
             m: { [key: string]: A };\n  l?: (A | null)[];\n}\n"
        );
    }

    #[test]
    fn tagged_variants_intersect_their_payload() {
        let out = ts(json!({"Payload": {"type":"object"}, "E": {"oneOf": [
            {"type": "string", "enum": ["a", "b"]},
            {"description": "Payload.", "type": "object",
             "properties": {"kind": {"type": "string", "const": "c"}},
             "$ref": "#/$defs/Payload", "required": ["kind"]}
        ]}}));
        assert!(out.contains("export type E =\n  | \"a\" | \"b\"\n  /** Payload. */\n  | {\n    kind: \"c\";\n  } & Payload;\n"));
    }

    #[test]
    fn intersections_keep_nullable_collections_grouped() {
        let out = ts(json!({"A": {"allOf": [
            {"type":["array", "null"], "items":true},
            {"type":["object", "null"], "additionalProperties":false}
        ]}}));
        assert_eq!(
            out,
            "export type A = (unknown[] | null) & ({ [key: string]: never } | null);\n"
        );
    }

    #[test]
    #[should_panic(expected = "unresolved $ref Missing")]
    fn unresolved_refs_fail_loudly() {
        ts(json!({"A": {"$ref":"#/$defs/Missing"}}));
    }

    #[test]
    #[should_panic(expected = "unsupported JSON Schema keyword `x-new-wire-shape`")]
    fn unfamiliar_extensions_inside_constraints_fail_loudly() {
        ts(json!({"A": {"not": {"x-new-wire-shape": true}}}));
    }

    #[test]
    #[should_panic(expected = "unsupported JSON Schema keyword `patternProperties`")]
    fn unknown_keywords_fail_loudly() {
        ts(json!({"A": {"type": "object", "patternProperties": {}}}));
    }
}
