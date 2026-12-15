//! Actual successful reads followed by policy changes, through both authenticated transports.
async fn group(mcp: bool) {
    let vectors = crate::controllers::presenters::test_support::repo_json(
        "vectors/agent_permissions_http.json",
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
async fn agent_permissions_rest_after_success() {
    group(false).await;
}
#[tokio::test]
async fn agent_permissions_mcp_after_success() {
    group(true).await;
}
