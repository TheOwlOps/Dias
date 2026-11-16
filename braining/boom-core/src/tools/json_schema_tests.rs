use super::*;
use serde_json::json;

fn ok(instance: &Value, schema: &Value) -> bool {
    validate(instance, schema).is_empty()
}

#[test]
fn scalar_types_and_bounds() {
    let schema = json!({"type": "object", "properties": {
        "name": {"type": "string", "minLength": 2},
        "price": {"type": "number", "minimum": 0},
        "count": {"type": "integer"},
        "ratio": {"type": "number", "exclusiveMinimum": 0, "exclusiveMaximum": 1}
    }, "required": ["name", "price"]});
    assert!(ok(&json!({"name": "ab", "price": 3.5, "count": 2, "ratio": 0.5}), &schema));
    assert!(!ok(&json!({"price": 1}), &schema), "missing required name");
    assert!(!ok(&json!({"name": "a", "price": 1}), &schema), "minLength");
    assert!(!ok(&json!({"name": "ab", "price": -1}), &schema), "minimum");
    assert!(!ok(&json!({"name": "ab", "price": 1, "count": 1.5}), &schema), "integer");
    assert!(ok(&json!({"name": "ab", "price": 1, "count": 2.0}), &schema), "2.0 is an integer");
    assert!(!ok(&json!({"name": "ab", "price": 1, "ratio": 1}), &schema), "exclusive max");
}

#[test]
fn arrays_objects_and_additional_properties() {
    let schema = json!({"type": "object", "properties": {
        "tags": {"type": "array", "items": {"type": "string"}, "minItems": 1, "uniqueItems": true}
    }, "additionalProperties": false});
    assert!(ok(&json!({"tags": ["a", "b"]}), &schema));
    assert!(!ok(&json!({"tags": []}), &schema), "minItems");
    assert!(!ok(&json!({"tags": ["a", "a"]}), &schema), "uniqueItems");
    assert!(!ok(&json!({"tags": [1]}), &schema), "item type");
    assert!(!ok(&json!({"tags": ["a"], "extra": 1}), &schema), "additionalProperties false");

    let tuple = json!({"type": "array", "items": [{"type": "string"}, {"type": "integer"}], "additionalItems": false});
    assert!(ok(&json!(["a", 1]), &tuple));
    assert!(!ok(&json!(["a", 1, 2]), &tuple), "tuple overflow");
    assert!(!ok(&json!(["a", "b"]), &tuple), "tuple item type");
}

#[test]
fn enum_const_pattern_and_combinators() {
    assert!(ok(&json!("red"), &json!({"enum": ["red", "blue"]})));
    assert!(!ok(&json!("green"), &json!({"enum": ["red", "blue"]})));
    assert!(ok(&json!(7), &json!({"const": 7})));
    assert!(!ok(&json!(8), &json!({"const": 7})));
    assert!(ok(&json!("abc-123"), &json!({"pattern": "^[a-z]+-[0-9]+$"})));
    assert!(!ok(&json!("ABC"), &json!({"pattern": "^[a-z]+$"})));
    assert!(ok(&json!(5), &json!({"anyOf": [{"type": "string"}, {"type": "integer", "minimum": 3}]})));
    assert!(!ok(&json!(2), &json!({"anyOf": [{"type": "string"}, {"type": "integer", "minimum": 3}]})));
    assert!(ok(&json!(5), &json!({"oneOf": [{"type": "integer"}, {"type": "number", "minimum": 10}]})));
    assert!(!ok(&json!(15), &json!({"oneOf": [{"type": "integer"}, {"type": "number", "minimum": 10}]})));
    assert!(ok(&json!("x"), &json!({"not": {"type": "integer"}})));
    assert!(!ok(&json!(3), &json!({"not": {"type": "integer"}})));
    assert!(ok(&json!(4), &json!({"allOf": [{"type": "integer"}, {"minimum": 2, "maximum": 9}]})));
    assert!(!ok(&json!(40), &json!({"allOf": [{"type": "integer"}, {"minimum": 2, "maximum": 9}]})));
}

#[test]
fn local_refs_resolve_and_cycles_are_bounded() {
    let schema = json!({
        "$defs": {"price": {"type": "number", "minimum": 0}},
        "type": "object",
        "properties": {"price": {"$ref": "#/$defs/price"}}
    });
    assert!(ok(&json!({"price": 1.5}), &schema));
    assert!(!ok(&json!({"price": -1}), &schema));
    // External refs are unsupported and must fail loudly, not pass.
    let external = json!({"$ref": "https://example.com/other.json"});
    assert!(!ok(&json!(1), &external));
    // A self-referential schema must terminate with an error, not hang.
    let cyclic = json!({"$ref": "#"});
    assert!(!ok(&json!(1), &cyclic));
}

#[test]
fn draft07_exclusive_bounds_bool_form() {
    let schema = json!({"type": "number", "minimum": 5, "exclusiveMinimum": true});
    assert!(!ok(&json!(5), &schema));
    assert!(ok(&json!(6), &schema));
    let schema2 = json!({"type": "number", "maximum": 5, "exclusiveMaximum": true});
    assert!(!ok(&json!(5), &schema2));
    assert!(ok(&json!(4), &schema2));
}

#[test]
fn shape_guard_rails() {
    assert!(check_schema_shape(&json!({"type": "object", "properties": {"a": {"type": "string"}}})).is_ok());
    // Too deep: nest `items` past the depth cap.
    let mut deep = json!({"type": "string"});
    for _ in 0..(MAX_SCHEMA_DEPTH + 3) {
        deep = json!({"type": "array", "items": deep});
    }
    let err = check_schema_shape(&deep).unwrap_err();
    assert!(err.contains("too deeply") || err.contains("too complex"), "err: {err}");
    // Too large: one giant description string.
    let big = json!({"type": "string", "description": "x".repeat(MAX_SCHEMA_CHARS + 1)});
    assert!(check_schema_shape(&big).unwrap_err().contains("too large"));
    // Not a schema at all.
    assert!(check_schema_shape(&json!("nope")).is_err());
    assert!(check_schema_shape(&json!(42)).is_err());
}

#[test]
fn error_paths_name_the_property() {
    let schema = json!({"type": "object", "properties": {
        "items": {"type": "array", "items": {"type": "object", "properties": {
            "price": {"type": "number"}
        }, "required": ["price"]}}
    }});
    let errors = validate(&json!({"items": [{"price": "free"}, {}]}), &schema);
    assert!(errors.iter().any(|e| e.contains("$.items[0].price")), "errors: {errors:?}");
    assert!(errors.iter().any(|e| e.contains("$.items[1]") && e.contains("price")), "errors: {errors:?}");
}
