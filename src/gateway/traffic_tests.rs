use super::*;

#[test]
fn logs_never_contain_query_or_userinfo() {
    assert_eq!(
        redact_target("https://user:password@github.com/a?token=secret#fragment"),
        "https://github.com/a"
    );
    assert_eq!(redact_target("/v2/a?token=secret"), "/v2/a");
}

#[tokio::test]
async fn test_traffic_log_ring_buffer_order_and_cap() {
    let log = TrafficLog::new();
    for i in 0..75 {
        log.push("GET", format!("/p/{i}"), "gh-proxy.com", true, 200, "test")
            .await;
    }
    let all = log.recent(100).await;
    assert_eq!(all.len(), MAX_RECORDS);
    assert_eq!(all[0].target, "/p/74");
    assert_eq!(all[MAX_RECORDS - 1].target, "/p/15");
}
