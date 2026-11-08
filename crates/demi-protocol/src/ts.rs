//! TypeScript types for `demi-bridge` (`bridge/src/protocol.ts`), generated
//! from the exported JSON Schema ([`crate::schema::json`]).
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

/// Keywords that only validate or annotate; TypeScript can't express them.
const IGNORED: &[&str] = &[
    "description",
    "title",
    "default",
    "format",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "not",
    "unevaluatedProperties",
    "discriminator",
    "$schema",
    "$defs",
];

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
         /** Result display cap, in UTF-8 bytes (not characters). */\n\
         export const RESULT_TEXT_CAP = {};\n",
        crate::PROTOCOL_VERSION,
        crate::delivery::MAX_WAIT_MS,
        crate::delivery::RESULT_TEXT_CAP
    ));
    let defs = schema["$defs"].as_object().expect("schema has $defs");
    for (name, node) in defs {
        out.push('\n');
        doc(&mut out, node, 0);
        let ty = convert(node);
        let lines = union_lines(node, &ty);
        match &ty {
            Ty::Object { .. } => {
                out.push_str(&format!("export interface {name} {}\n", render(&ty, 0)));
            }
            _ if lines.len() > 1 => {
                out.push_str(&format!("export type {name} =\n"));
                for (i, (doc, member)) in lines.iter().enumerate() {
                    if let Some(d) = doc {
                        comment(&mut out, d, 1);
                    }
                    out.push_str(&format!("  | {}", render_in(member, 1, Ctx::Union)));
                    out.push_str(if i + 1 == lines.len() { ";\n" } else { "\n" });
                }
            }
            _ => out.push_str(&format!("export type {name} = {};\n", render(&ty, 0))),
        }
    }
    if let Some(methods) = schema.get("x-daemon-methods").and_then(Value::as_object) {
        out.push_str("\n/** Served daemon methods (connection-scoped and ordinary). */\nexport const method = {\n");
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
                render(&convert(&entry["params"]), 1),
                render(&convert(&entry["result"]), 1)
            ));
        }
        out.push_str(
            r#"}

export type Method = keyof Methods;
export type MethodParams<M extends Method> = Methods[M]["params"];
export type MethodResult<M extends Method> = Methods[M]["result"];

// A union of complete call tuples keeps method and params correlated,
// even for explicit generics or union-valued method variables.
export type CallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>] : [params: MethodParams<M>];
export type IsolatedCallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>, signal?: AbortSignal]
  : [params: MethodParams<M>, signal?: AbortSignal];
export type CallArgs = {
  [M in Method]: [method: M, ...params: CallParams<M>]
}[Method];
export type IsolatedCallArgs = {
  [M in Method]: [method: M, ...params: IsolatedCallParams<M>]
}[Method];
"#,
        );
    }
    if let Some(branches) = schema["$defs"]["Notification"]["oneOf"].as_array() {
        out.push_str("\n/** Notification discriminants from the Rust Notification union. */\nexport const notification = {\n");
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

/// A union definition's members, one per line, each with its branch's
/// description when the definition is a bare `oneOf`/`anyOf`.
fn union_lines(node: &Value, ty: &Ty) -> Vec<(Option<String>, Ty)> {
    let Ty::Union(members) = ty else {
        return Vec::new();
    };
    let bare = node.as_object().is_some_and(|o| {
        o.keys().all(|k| {
            ["oneOf", "anyOf", "description", "title", "discriminator"].contains(&k.as_str())
        })
    });
    let branches = ["oneOf", "anyOf"]
        .iter()
        .find_map(|k| node.get(k).and_then(Value::as_array));
    let Some(branches) = branches.filter(|_| bare) else {
        return members.iter().map(|m| (None, m.clone())).collect();
    };
    let mut lines: Vec<(Option<String>, Ty)> = Vec::new();
    for branch in branches {
        let mut doc = branch
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let flat = match convert(branch) {
            Ty::Union(inner) => inner,
            other => vec![other],
        };
        for member in flat {
            if !lines.iter().any(|(_, m)| *m == member) {
                lines.push((doc.take(), member));
            }
        }
    }
    lines
}

#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Unknown,
    Prim(&'static str),
    /// A JSON literal.
    Lit(String),
    Ref(String),
    Array(Box<Ty>),
    Object {
        props: Vec<Prop>,
        index: Option<Box<Ty>>,
    },
    Union(Vec<Ty>),
    Inter(Vec<Ty>),
}

#[derive(Debug, Clone, PartialEq)]
struct Prop {
    name: String,
    optional: bool,
    ty: Ty,
    doc: Option<String>,
}

fn convert(node: &Value) -> Ty {
    let obj = match node {
        Value::Bool(true) => return Ty::Unknown,
        Value::Bool(false) => return Ty::Prim("never"),
        Value::Object(o) => o,
        other => panic!("unexpected schema node {other}"),
    };
    for key in obj.keys() {
        let known = IGNORED.contains(&key.as_str())
            || key.starts_with("x-")
            || [
                "$ref",
                "const",
                "enum",
                "type",
                "properties",
                "required",
                "additionalProperties",
                "items",
                "oneOf",
                "anyOf",
                "allOf",
            ]
            .contains(&key.as_str());
        assert!(known, "unsupported JSON Schema keyword `{key}` in {node}");
    }

    let mut parts = Vec::new();
    if let Some(r) = obj.get("$ref") {
        let r = r.as_str().expect("$ref is a string");
        let name = r.strip_prefix("#/$defs/").expect("$ref points into $defs");
        parts.push(Ty::Ref(name.to_owned()));
    }
    if let Some(c) = obj.get("const") {
        parts.push(Ty::Lit(c.to_string()));
    } else if let Some(e) = obj.get("enum") {
        let lits = e.as_array().expect("enum is an array");
        parts.push(union(lits.iter().map(|v| Ty::Lit(v.to_string())).collect()));
    } else if let Some(t) = obj.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s],
            Value::Array(a) => a.iter().map(|v| v.as_str().expect("type name")).collect(),
            other => panic!("unexpected type {other}"),
        };
        // An object part that only restates `type: object` next to a `$ref`
        // or a union adds nothing.
        let bare = !obj.contains_key("properties") && !obj.contains_key("additionalProperties");
        let others = obj.contains_key("$ref")
            || obj.contains_key("oneOf")
            || obj.contains_key("anyOf")
            || obj.contains_key("allOf");
        let mut alts = Vec::new();
        for t in types {
            match t {
                "object" if bare && others && alts.is_empty() => {}
                "object" => alts.push(object(obj)),
                "array" => alts.push(Ty::Array(Box::new(
                    obj.get("items").map(convert).unwrap_or(Ty::Unknown),
                ))),
                "string" => alts.push(Ty::Prim("string")),
                "integer" | "number" => alts.push(Ty::Prim("number")),
                "boolean" => alts.push(Ty::Prim("boolean")),
                "null" => alts.push(Ty::Prim("null")),
                other => panic!("unexpected type {other}"),
            }
        }
        if !alts.is_empty() {
            parts.push(union(alts));
        }
    } else if obj.contains_key("properties") {
        parts.push(object(obj));
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(branches) = obj.get(key) {
            let branches = branches.as_array().expect("branches are an array");
            parts.push(union(branches.iter().map(convert).collect()));
        }
    }
    if let Some(all) = obj.get("allOf") {
        parts.extend(
            all.as_array()
                .expect("allOf is an array")
                .iter()
                .map(convert),
        );
    }

    match parts.len() {
        0 => Ty::Unknown,
        1 => parts.pop().expect("one part"),
        _ => {
            // The discriminant object reads best first: `{ kind: "x" } & X`.
            parts.sort_by_key(|p| !matches!(p, Ty::Object { .. }));
            Ty::Inter(parts)
        }
    }
}

fn object(obj: &Map<String, Value>) -> Ty {
    let required: Vec<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let props: Vec<Prop> = obj
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| {
            props
                .iter()
                .map(|(name, schema)| Prop {
                    name: name.clone(),
                    optional: !required.contains(&name.as_str()),
                    ty: convert(schema),
                    doc: schema
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                })
                .collect()
        })
        .unwrap_or_default();
    let index = match obj.get("additionalProperties") {
        Some(Value::Bool(false)) if props.is_empty() => Some(Box::new(Ty::Prim("never"))),
        None | Some(Value::Bool(false)) => None,
        Some(schema) => Some(Box::new(convert(schema))),
    };
    Ty::Object { props, index }
}

/// A flattened, de-duplicated union; one member stands alone.
fn union(members: Vec<Ty>) -> Ty {
    let mut out: Vec<Ty> = Vec::new();
    for m in members {
        let flat = match m {
            Ty::Union(inner) => inner,
            other => vec![other],
        };
        for m in flat {
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    if out.len() == 1 {
        out.pop().expect("one member")
    } else {
        Ty::Union(out)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Top,
    Union,
    Inter,
    Array,
}

fn render(ty: &Ty, indent: usize) -> String {
    render_in(ty, indent, Ctx::Top)
}

fn render_in(ty: &Ty, indent: usize, ctx: Ctx) -> String {
    match ty {
        Ty::Unknown => "unknown".into(),
        Ty::Prim(p) => (*p).into(),
        Ty::Lit(l) => l.clone(),
        Ty::Ref(r) => r.clone(),
        Ty::Array(inner) => format!("{}[]", render_in(inner, indent, Ctx::Array)),
        Ty::Union(members) => {
            let s = members
                .iter()
                .map(|m| render_in(m, indent, Ctx::Union))
                .collect::<Vec<_>>()
                .join(" | ");
            if matches!(ctx, Ctx::Inter | Ctx::Array) {
                format!("({s})")
            } else {
                s
            }
        }
        Ty::Inter(parts) => {
            let s = parts
                .iter()
                .map(|p| render_in(p, indent, Ctx::Inter))
                .collect::<Vec<_>>()
                .join(" & ");
            if ctx == Ctx::Array {
                format!("({s})")
            } else {
                s
            }
        }
        Ty::Object { props, index } => {
            if props.is_empty() {
                let value = index.as_deref().unwrap_or(&Ty::Unknown);
                return format!("{{ [key: string]: {} }}", render(value, indent));
            }
            // Top-level interfaces always take the block form.
            let nested = !(ctx == Ctx::Top && indent == 0);
            if nested && index.is_none() && props.iter().all(|p| p.doc.is_none()) {
                let one_line = props
                    .iter()
                    .map(|p| {
                        let opt = if p.optional { "?" } else { "" };
                        format!("{}{opt}: {}", prop_name(&p.name), render(&p.ty, indent))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                if one_line.len() <= 60 && !one_line.contains('\n') {
                    return format!("{{ {one_line} }}");
                }
            }
            let pad = "  ".repeat(indent + 1);
            let mut s = String::from("{\n");
            for p in props {
                if let Some(d) = &p.doc {
                    comment(&mut s, d, indent + 1);
                }
                let opt = if p.optional { "?" } else { "" };
                s.push_str(&format!(
                    "{pad}{}{opt}: {};\n",
                    prop_name(&p.name),
                    render(&p.ty, indent + 1)
                ));
            }
            if let Some(value) = index {
                s.push_str(&format!(
                    "{pad}[key: string]: {};\n",
                    render(value, indent + 1)
                ));
            }
            s.push_str(&"  ".repeat(indent));
            s.push('}');
            s
        }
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
    if let Some(d) = node.get("description").and_then(Value::as_str) {
        comment(out, d, indent);
    }
}

fn comment(out: &mut String, text: &str, indent: usize) {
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
                "m": {"type": "object", "additionalProperties": {"$ref": "#/$defs/B"}},
                "l": {"type": "array", "items": {"anyOf": [{"$ref": "#/$defs/B"}, {"type": "null"}]}}
            }, "required": ["x", "m"]}})),
            "export interface A {\n  x: string;\n  \"y-z\"?: number | null;\n  \
             m: { [key: string]: B };\n  l?: (B | null)[];\n}\n"
        );
    }

    #[test]
    fn tagged_variants_intersect_their_payload() {
        assert_eq!(
            ts(json!({"E": {"oneOf": [
                {"type": "string", "enum": ["a", "b"]},
                {"description": "Payload.", "type": "object",
                 "properties": {"kind": {"type": "string", "const": "c"}},
                 "$ref": "#/$defs/C", "required": ["kind"]}
            ]}})),
            "export type E =\n  | \"a\"\n  | \"b\"\n  /** Payload. */\n  | { kind: \"c\" } & C;\n"
        );
    }

    #[test]
    #[should_panic(expected = "unsupported JSON Schema keyword `patternProperties`")]
    fn unknown_keywords_fail_loudly() {
        ts(json!({"A": {"type": "object", "patternProperties": {}}}));
    }
}
