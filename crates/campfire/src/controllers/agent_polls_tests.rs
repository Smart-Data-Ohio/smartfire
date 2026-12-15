//! Shared Poll operations through both authenticated transports.
async fn group(mcp: bool) {
    let vectors =
        crate::controllers::presenters::test_support::repo_json("vectors/agent_polls_http.json");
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
async fn agent_polls_rest_bytes() {
    group(false).await;
}
#[tokio::test]
async fn agent_polls_mcp_bytes() {
    group(true).await;
}
