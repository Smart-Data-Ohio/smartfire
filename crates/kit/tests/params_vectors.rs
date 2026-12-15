//! Differential check of the params parser against Rails' `ParamBuilder.from_query_string`,
//! using vectors generated in the reference container by `params_vectors.rb`.

#[test]
fn query_strings_parse_like_rails() {
    static VECTORS: std::sync::OnceLock<Vec<serde_json::Value>> = std::sync::OnceLock::new();
    let vectors = VECTORS.get_or_init(|| {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/params_vectors.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        serde_json::from_str(&text).expect("params_vectors.json")
    });
    let mut failures = Vec::new();
    for vector in vectors {
        let input = vector["input"].as_str().unwrap();
        let actual = campfire_kit::parse_nested(input);
        if actual != vector["output"] {
            failures.push(format!(
                "{input:?}\n  rails: {}\n  ours:  {actual}",
                vector["output"]
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        vectors.len(),
        failures.join("\n")
    );
}
