#[test]
fn ws17_presence_ids_match_ruby_integer_coercion() {
    let vectors = crate::controllers::presenters::test_support::repo_json(
        "crates/db/src/tests/ws17_vectors.json",
    );
    for row in vectors["integer_coercions"].as_array().unwrap() {
        let expected = if row["output"].is_null() {
            None
        } else {
            Some(row["output"].as_i64())
        };
        assert_eq!(super::integer_id(&row["input"]), expected, "{row}");
    }
}
