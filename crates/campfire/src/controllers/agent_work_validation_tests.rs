//! Rails validation and permission precedence while WS12 writes remain flagged.
async fn group(mcp: bool) {
    let vectors = crate::controllers::presenters::test_support::repo_json(
        "vectors/agent_work_validation_http.json",
    );
    for case in vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["name"].as_str().unwrap().starts_with("mcp_") == mcp)
    {
        super::agent_reads_tests::check(case).await;
    }
}
#[tokio::test]
async fn agent_work_validation_rest_bytes() {
    group(false).await;
}
#[tokio::test]
async fn agent_work_validation_mcp_bytes() {
    group(true).await;
}
