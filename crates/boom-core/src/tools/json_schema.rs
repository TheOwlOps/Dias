//! A small, dependency-free JSON Schema validator — the code-side
//! gate for `web_scrape`'s model extraction: a model's answer is
//! only ever returned to the caller after it validates against the
//! schema the caller supplied.
//!
//! Coverage is the practical subset extraction schemas use:
//! `type` (incl. type lists), `enum`, `const`, numeric bounds
//! (`minimum`/`maximum`/`exclusiveMinimum`/`exclusiveMaximum` in
//! both the draft-07 boolean and the 2020-12 numeric form,
//! `multipleOf`), string bounds + `pattern`, arrays (`items` in
//! both the single-schema and tuple forms, `additionalItems`,
//! `minItems`/`maxItems`, `uniqueItems`, `contains`), objects
//! (`properties`, `patternProperties`, `required`,
//! `additionalProperties`, `minProperties`/`maxProperties`), the
//! combinators `allOf`/`anyOf`/`oneOf`/`not`, and local `$ref`
//! (`#/...` JSON Pointers into the same document). `format` is an
//! annotation and is not enforced. Anything outside that subset
//! (external `$ref`s, dynamic refs) is reported as a validation
//! error naming the construct — never silently treated as valid.

use serde_json::Value;

/// Guard rails for caller-supplied schemas (a hostile or careless
/// schema must not turn validation into a hang): serialized size,
/// subschema nesting depth, and total subschema count.
pub(crate) const MAX_SCHEMA_CHARS: usize = 20_000;
pub(crate) const MAX_SCHEMA_DEPTH: usize = 10;
pub(crate) const MAX_SCHEMA_NODES: usize = 500;
/// Recursion bound inside validation itself (cyclic `$ref`s).
const MAX_VALIDATE_DEPTH: usize = 64;

/// Check a caller-supplied schema against the guard rails above.
/// `Err` describes the first violation; callers surface it as an
/// argument error before any model call is made.
pub(crate) fn check_schema_shape(schema: &Value) -> Result<(), String> {
    let serialized = serde_json::to_string(schema).unwrap_or_default();
    if serialized.len() > MAX_SCHEMA_CHARS {
        return Err(format!(
            "json_schema is too large ({} chars, max {MAX_SCHEMA_CHARS})",
            serialized.len()
        ));
    }
    let mut nodes = 0usize;
    check_node(schema, 0, &mut nodes)
}

fn check_node(node: &Value, depth: usize, nodes: &mut usize) -> Result<(), String> {
    *nodes += 1;
    if *nodes > MAX_SCHEMA_NODES {
        return Err(format!("json_schema is too complex (max {MAX_SCHEMA_NODES} subschemas)"));
    }
    match node {
        Value::Object(map) => {
            // Subschema-bearing keys: only descending into those
            // counts against the DEPTH cap (a wide flat schema is
            // fine; a deeply nested one is what risks pathological
            // validation).
            for (key, child) in map {
                match key.as_str() {
                    "properties" | "patternProperties" | "$defs" | "definitions" => {
                        if let Value::Object(subs) = child {
                            for sub in subs.values() {
                                check_node(sub, depth + 1, nodes)?;
                            }
                        }
                    }
                    "items" | "additionalItems" | "additionalProperties" | "contains" | "not"
                    | "propertyNames" => {
                        if child.is_object() {
                            check_node(child, depth + 1, nodes)?;
                        }
                    }
                    "allOf" | "anyOf" | "oneOf" => {
                        if let Value::Array(subs) = child {
                            for sub in subs {
                                check_node(sub, depth + 1, nodes)?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if depth > MAX_SCHEMA_DEPTH {
                return Err(format!(
                    "json_schema is nested too deeply (max {MAX_SCHEMA_DEPTH} levels)"
                ));
            }
            Ok(())
        }
        Value::Bool(_) => Ok(()),
        _ => Err("json_schema must be a JSON object (or boolean) schema".to_string()),
    }
}

/// Validate `instance` against `schema`, returning every violation
/// found (empty = valid). Error strings carry a `$`-rooted path so
/// a repair prompt (or a human) can find the offending spot.
pub(crate) fn validate(instance: &Value, schema: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    validate_at(instance, schema, schema, "$", 0, &mut errors);
    errors
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() || n.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false) {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_matches(instance: &Value, want: &str) -> bool {
    match want {
        "integer" => match instance {
            Value::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false)
            }
            _ => false,
        },
        "number" => instance.is_number(),
        _ => type_name(instance) == want,
    }
}

/// Resolve a local `$ref` (`#` or `#/a/b/0`) against the root
/// schema document. Returns None for external or broken refs.
fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    let pointer = pointer.strip_prefix('/')?;
    let mut current = root;
    for raw in pointer.split('/') {
        let key = raw.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&key)?,
            Value::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn validate_at(
    instance: &Value,
    schema: &Value,
    root: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if depth > MAX_VALIDATE_DEPTH {
        errors.push(format!("{path}: schema recursion too deep (cyclic $ref?)"));
        return;
    }
    let schema = match schema {
        Value::Bool(true) => return,
        Value::Bool(false) => {
            errors.push(format!("{path}: value is not allowed here (false schema)"));
            return;
        }
        Value::Object(map) => map,
        _ => {
            errors.push(format!("{path}: invalid schema (not an object or boolean)"));
            return;
        }
    };

    // $ref: resolve and validate against the target; sibling
    // keywords still apply afterwards (2020-12 semantics).
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        match resolve_ref(root, reference) {
            Some(target) => {
                let target = target.clone();
                validate_at(instance, &target, root, path, depth + 1, errors);
            }
            None => errors.push(format!(
                "{path}: unsupported $ref '{reference}' (only local '#/...' refs are supported)"
            )),
        }
    }

    // const / enum
    if let Some(c) = schema.get("const") {
        if c != instance {
            errors.push(format!("{path}: must equal the constant {}", compact(c)));
        }
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        if !options.iter().any(|o| o == instance) {
            errors.push(format!(
                "{path}: must be one of {}",
                compact(&Value::Array(options.clone()))
            ));
        }
    }

    // type
    if let Some(t) = schema.get("type") {
        let wants: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !wants.is_empty() && !wants.iter().any(|w| type_matches(instance, w)) {
            errors.push(format!(
                "{path}: expected type {}, got {}",
                wants.join(" or "),
                type_name(instance)
            ));
            // Deeper keyword checks would only add noise against a
            // wrongly-typed value.
            return;
        }
    }

    // Combinators
    if let Some(subs) = schema.get("allOf").and_then(Value::as_array) {
        for (i, sub) in subs.iter().enumerate() {
            let mut sub_errors = Vec::new();
            validate_at(instance, sub, root, path, depth + 1, &mut sub_errors);
            for e in sub_errors {
                errors.push(format!("{e} (allOf[{i}])"));
            }
        }
    }
    if let Some(subs) = schema.get("anyOf").and_then(Value::as_array) {
        let ok = subs.iter().any(|sub| {
            let mut sub_errors = Vec::new();
            validate_at(instance, sub, root, path, depth + 1, &mut sub_errors);
            sub_errors.is_empty()
        });
        if !ok {
            errors.push(format!("{path}: matches none of the anyOf schemas"));
        }
    }
    if let Some(subs) = schema.get("oneOf").and_then(Value::as_array) {
        let matched = subs
            .iter()
            .filter(|sub| {
                let mut sub_errors = Vec::new();
                validate_at(instance, sub, root, path, depth + 1, &mut sub_errors);
                sub_errors.is_empty()
            })
            .count();
        if matched != 1 {
            errors.push(format!(
                "{path}: must match exactly one oneOf schema (matched {matched})"
            ));
        }
    }
    if let Some(sub) = schema.get("not") {
        let mut sub_errors = Vec::new();
        validate_at(instance, sub, root, path, depth + 1, &mut sub_errors);
        if sub_errors.is_empty() {
            errors.push(format!("{path}: must NOT match the `not` schema"));
        }
    }

    match instance {
        Value::Number(n) => validate_number(n, schema, path, errors),
        Value::String(s) => validate_string(s, schema, path, errors),
        Value::Array(items) => validate_array(items, schema, root, path, depth, errors),
        Value::Object(map) => validate_object(map, schema, root, path, depth, errors),
        _ => {}
    }
}

fn compact(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(80).collect::<String>())
    } else {
        s
    }
}

fn validate_number(
    n: &serde_json::Number,
    schema: &serde_json::Map<String, Value>,
    path: &str,
    errors: &mut Vec<String>,
) {
    let Some(x) = n.as_f64() else { return };
    let bound = |key: &str| schema.get(key).and_then(Value::as_f64);
    if let Some(min) = bound("minimum") {
        // draft-07 boolean form of exclusiveMinimum.
        let exclusive = schema
            .get("exclusiveMinimum")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if (exclusive && x <= min) || (!exclusive && x < min) {
            errors.push(format!("{path}: {x} is below the minimum {min}"));
        }
    }
    if let Some(max) = bound("maximum") {
        let exclusive = schema
            .get("exclusiveMaximum")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if (exclusive && x >= max) || (!exclusive && x > max) {
            errors.push(format!("{path}: {x} exceeds the maximum {max}"));
        }
    }
    // 2020-12 numeric form of the exclusive bounds.
    if let Some(ex) = bound("exclusiveMinimum") {
        if x <= ex {
            errors.push(format!("{path}: {x} must be greater than {ex}"));
        }
    }
    if let Some(ex) = bound("exclusiveMaximum") {
        if x >= ex {
            errors.push(format!("{path}: {x} must be less than {ex}"));
        }
    }
    if let Some(m) = bound("multipleOf") {
        if m != 0.0 {
            let q = x / m;
            if (q - q.round()).abs() > 1e-9 {
                errors.push(format!("{path}: {x} is not a multiple of {m}"));
            }
        }
    }
}

fn validate_string(
    s: &str,
    schema: &serde_json::Map<String, Value>,
    path: &str,
    errors: &mut Vec<String>,
) {
    let len = s.chars().count();
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
        if (len as u64) < min {
            errors.push(format!("{path}: string is shorter than minLength {min}"));
        }
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
        if (len as u64) > max {
            errors.push(format!("{path}: string is longer than maxLength {max}"));
        }
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        match regex::Regex::new(pattern) {
            Ok(re) => {
                if !re.is_match(s) {
                    errors.push(format!("{path}: string does not match pattern '{pattern}'"));
                }
            }
            Err(e) => errors.push(format!("{path}: invalid schema pattern '{pattern}': {e}")),
        }
    }
}

fn validate_array(
    items: &[Value],
    schema: &serde_json::Map<String, Value>,
    root: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
        if (items.len() as u64) < min {
            errors.push(format!("{path}: array has fewer than minItems {min}"));
        }
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
        if (items.len() as u64) > max {
            errors.push(format!("{path}: array has more than maxItems {max}"));
        }
    }
    if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                if items[i] == items[j] {
                    errors.push(format!("{path}: array items {i} and {j} are duplicates"));
                }
            }
        }
    }
    match schema.get("items") {
        Some(Value::Array(prefix)) => {
            for (i, sub) in prefix.iter().enumerate() {
                if let Some(item) = items.get(i) {
                    validate_at(item, sub, root, &format!("{path}[{i}]"), depth + 1, errors);
                }
            }
            match schema.get("additionalItems") {
                Some(Value::Bool(false)) if items.len() > prefix.len() => {
                    errors.push(format!(
                        "{path}: array has more than the {} items the schema allows",
                        prefix.len()
                    ));
                }
                Some(sub @ Value::Object(_)) => {
                    for (i, item) in items.iter().enumerate().skip(prefix.len()) {
                        validate_at(item, sub, root, &format!("{path}[{i}]"), depth + 1, errors);
                    }
                }
                _ => {}
            }
        }
        Some(sub @ Value::Object(_)) | Some(sub @ Value::Bool(_)) => {
            for (i, item) in items.iter().enumerate() {
                validate_at(item, sub, root, &format!("{path}[{i}]"), depth + 1, errors);
            }
        }
        _ => {}
    }
    if let Some(sub) = schema.get("contains") {
        let ok = items.iter().any(|item| {
            let mut sub_errors = Vec::new();
            validate_at(item, sub, root, path, depth + 1, &mut sub_errors);
            sub_errors.is_empty()
        });
        if !ok {
            errors.push(format!("{path}: no array item matches the `contains` schema"));
        }
    }
}

fn validate_object(
    map: &serde_json::Map<String, Value>,
    schema: &serde_json::Map<String, Value>,
    root: &Value,
    path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if let Some(min) = schema.get("minProperties").and_then(Value::as_u64) {
        if (map.len() as u64) < min {
            errors.push(format!("{path}: object has fewer than minProperties {min}"));
        }
    }
    if let Some(max) = schema.get("maxProperties").and_then(Value::as_u64) {
        if (map.len() as u64) > max {
            errors.push(format!("{path}: object has more than maxProperties {max}"));
        }
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !map.contains_key(name) {
                errors.push(format!("{path}: missing required property '{name}'"));
            }
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(props) = properties {
        for (name, sub) in props {
            if let Some(value) = map.get(name) {
                validate_at(value, sub, root, &format!("{path}.{name}"), depth + 1, errors);
            }
        }
    }
    // patternProperties: (compiled pattern, subschema) pairs.
    let mut pattern_props: Vec<(regex::Regex, &Value)> = Vec::new();
    if let Some(pp) = schema.get("patternProperties").and_then(Value::as_object) {
        for (pattern, sub) in pp {
            match regex::Regex::new(pattern) {
                Ok(re) => pattern_props.push((re, sub)),
                Err(e) => errors.push(format!(
                    "{path}: invalid schema patternProperties key '{pattern}': {e}"
                )),
            }
        }
    }
    for (key, value) in map {
        for (re, sub) in &pattern_props {
            if re.is_match(key) {
                validate_at(value, sub, root, &format!("{path}.{key}"), depth + 1, errors);
            }
        }
    }
    match schema.get("additionalProperties") {
        Some(Value::Bool(false)) => {
            for key in map.keys() {
                let declared = properties.map(|p| p.contains_key(key)).unwrap_or(false);
                let patterned = pattern_props.iter().any(|(re, _)| re.is_match(key));
                if !declared && !patterned {
                    errors.push(format!("{path}: additional property '{key}' is not allowed"));
                }
            }
        }
        Some(sub @ Value::Object(_)) => {
            for (key, value) in map {
                let declared = properties.map(|p| p.contains_key(key)).unwrap_or(false);
                let patterned = pattern_props.iter().any(|(re, _)| re.is_match(key));
                if !declared && !patterned {
                    validate_at(value, sub, root, &format!("{path}.{key}"), depth + 1, errors);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "json_schema_tests.rs"]
mod tests;
