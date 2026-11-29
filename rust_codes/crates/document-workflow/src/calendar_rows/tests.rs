//! Account-specific projections use the EIP receipt only after the reference and source lines agree.
use super::*;

fn span(line: usize) -> Value {
    json!([{"source_id":"S1","start_line":line,"end_line":line}])
}
fn source(lines: &[&str]) -> Source {
    Source {
        source_id: "S1".into(),
        lines: lines.iter().map(|s| s.to_string()).collect(),
        structural_lines: Default::default(),
    }
}
fn event() -> Value {
    json!({"status":"current","action":"提送評估報告","title":"提送評估報告","description_spans":span(1),
        "evidence_spans":{"relevance":span(1),"title":span(1),"action":span(1),"start_date":[],"end_date":[]}})
}
fn doc() -> Value {
    json!({"reference_number":"工作字001","issued":{"gregorian":"2020/01/01","roc":"109年1月1日"},"subject":"提送評估報告"})
}
fn policy(reference: &str, tracking: bool) -> DatePolicy {
    let detail = json!({"fields":[{"label":"收文日期","value":"109年1月3日"},{"label":"發文字號","value":reference}]});
    DatePolicy::new(&doc(), &detail, tracking).unwrap()
}
fn collect_event(event: &Value, lines: &[&str], policy: &DatePolicy) -> (Input, Vec<String>) {
    let (mut input, warnings) = collect(
        &json!({"events":[event]}),
        vec![source(lines)],
        &doc(),
        Some(policy),
    )
    .unwrap();
    input.shared = true;
    (input, warnings)
}
fn check(input: &Input, line: usize) -> Review {
    let reply = json!({"checks":[{"index":0,"decision":"keep","target":null,"reason":"原文相符","evidence_spans":span(line)}],"issues":[]});
    semantic_review::review(input, serde_json::from_value(reply).unwrap()).unwrap()
}
#[test]
fn tracking_requires_opt_in_receipt_match_and_independent_action_citation() {
    let mut event = event();
    event["assignment"] = json!({"date_basis":"unspecified","tracking_reminder":{"days_after_anchor":2,"reason":"確認進度"}});
    let lines = ["請貴公司提送評估報告。", "其他事項"];
    let (input, warnings) = collect_event(&event, &lines, &policy("工作字001", true));
    assert!(warnings.is_empty());
    let prepared = input.prepare().unwrap().message;
    assert!(prepared["events"][0]["start_date"].is_null());
    assert!(
        prepared["tracking_reminders"][0]
            .get("anchor_date")
            .is_none()
    );
    let (rows, warnings) = project(&input, check(&input, 1), &doc(), &json!({}), vec![]).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(rows[0][2], "2020/01/05");
    assert!(rows[0][11].contains("EIP 收文日期"));
    let (estimated, tracking) = audit(&input, &check(&input, 1), &doc());
    assert_eq!(estimated.len() + tracking.len(), 1);
    let proof = estimated.first().or(tracking.first()).unwrap();
    assert_eq!(proof["reference_number"], "工作字001");
    assert_eq!(proof["receipt_date_recorded"], true);
    assert!(!check(&input, 2).approved);
    let (estimated, tracking) = audit(&input, &check(&input, 2), &doc());
    assert!(estimated.is_empty() && tracking.is_empty());
    let (other, _) = collect_event(&event, &lines, &policy("其他字002", true));
    assert_eq!(other.candidates[0].event["start_date"], "2020-01-03");
    assert!(
        !collect_event(&event, &lines, &policy("工作字001", false))
            .1
            .is_empty()
    );
    assert!(
        !collect_event(
            &event,
            &["文到3日內提送評估報告。"],
            &policy("工作字001", true)
        )
        .1
        .is_empty()
    );
}
#[test]
fn relative_estimate_uses_receipt_and_rechecks_the_original_period() {
    let mut e = event();
    e["assignment"] = json!({"date_basis":"relative","relative_deadline":{"anchor":"receipt","days":3,"day_type":"calendar_days","include_anchor_day":false}});
    let lines = ["文到3日內提送評估報告。", "其餘函件如下"];
    let (input, warnings) = collect_event(&e, &lines, &policy("工作字001", false));
    assert!(warnings.is_empty());
    let prepared = input.prepare().unwrap().message;
    assert!(prepared["date_calculations"][0].get("deadline").is_none());
    let (rows, warnings) = project(&input, check(&input, 1), &doc(), &json!({}), vec![]).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(rows[0][2], "2020/01/06");
    assert!(rows[0][11].contains("期限"));
    let (estimated, tracking) = audit(&input, &check(&input, 1), &doc());
    assert_eq!(estimated.len() + tracking.len(), 1);
    let proof = estimated.first().or(tracking.first()).unwrap();
    assert_eq!(proof["reference_number"], "工作字001");
    assert_eq!(proof["receipt_date_recorded"], true);
    assert!(!check(&input, 2).approved);
    let (estimated, tracking) = audit(&input, &check(&input, 2), &doc());
    assert!(estimated.is_empty() && tracking.is_empty());
    e["assignment"]["relative_deadline"]["days"] = json!(4);
    assert!(
        !collect_event(&e, &lines, &policy("工作字001", false))
            .1
            .is_empty()
    );
}
#[test]
fn only_the_source_verified_project_heading_can_select_eip_members() {
    let mut e = event();
    e["project_name"] = json!("幸福工程");
    e["start_date"] = json!("2099-10-12");
    e["evidence_spans"]["start_date"] = span(1);
    e["description_spans"] = json!([{"source_id":"S1","start_line":1,"end_line":3}]);
    let lines = [
        "2099年10月12日提送評估報告。",
        "工程名稱：來函提及的其他專案",
        "本案為幸福工程",
    ];
    let (input, warnings) = collect_event(&e, &lines, &policy("工作字001", false));
    assert!(warnings.is_empty());
    let (rows, warnings) = project(&input, check(&input, 1), &doc(), &json!({}), vec![]).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(
        rows[0][11]
            .lines()
            .filter(|s| s.starts_with("工程名稱"))
            .collect::<Vec<_>>(),
        vec!["工程名稱：幸福工程"]
    );
    assert!(rows[0][11].contains("引文：工程名稱"));
}
#[test]
fn optional_preparations_require_separate_overlapping_sources_and_deduplicate_the_day() {
    let mut e = event();
    e["start_date"] = json!("2099-10-12");
    e["evidence_spans"]["start_date"] = span(1);
    let suggestion = json!({"days_before":2,"start_time":"09:00","end_time":"10:30","action":"核對報告內容","reason":"先確認資料齊全","evidence_spans":span(2)});
    e["preparation_reminders"] = json!([suggestion, suggestion]);
    let lines = ["2099年10月12日提送評估報告。", "請先核對報告內容。"];
    let (input, warnings) = collect_event(&e, &lines, &policy("工作字001", true));
    assert!(warnings.is_empty());
    let prepared = input.prepare().unwrap();
    let proposals =
        preparations::Proposals::new(&input, &prepared.message, &check(&input, 1)).unwrap();
    assert_eq!(
        proposals.prepare(&prepared.message).unwrap().message["suggestions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let checks = |line| json!({"checks":[{"index":0,"decision":"keep","reason":"依原文辦理","evidence_spans":span(line)},{"index":1,"decision":"keep","reason":"依原文辦理","evidence_spans":span(line)}]});
    assert!(proposals.validate(&input, &checks(1)).is_err());
    let kept = proposals.validate(&input, &checks(2)).unwrap();
    let (rows, _) = proposals
        .rows(&kept, &input, &doc(), &json!({}), "2099-10-01")
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&rows[0][2], &rows[0][10]),
        (&"2099/10/10".to_string(), &"真".to_string())
    );
    assert!(rows[0][11].contains("非公文明訂期限"));
    assert!(
        proposals
            .rows(&kept, &input, &doc(), &json!({}), "2099-10-11")
            .unwrap()
            .0
            .is_empty()
    );
}

#[test]
fn only_matching_slots_merge_and_keep_all_verified_clauses() {
    let mut e = event();
    e["start_date"] = json!("2099-10-12");
    e["evidence_spans"]["start_date"] = span(1);
    let mut second = e.clone();
    second["description_spans"] = span(2);
    let records = json!({"events":[e,second]});
    let (mut input, warnings) = collect(
        &records,
        vec![source(&[
            "2099年10月12日提送評估報告。",
            "報告須附工程清單。",
        ])],
        &doc(),
        Some(&policy("工作字001", false)),
    )
    .unwrap();
    assert!(warnings.is_empty());
    let checks = json!({"issues":[],"checks":[{"index":0,"decision":"keep","target":null,"reason":"保留原定行程","evidence_spans":span(1)}, {"index":1,"decision":"merge","target":0,"reason":"同一行程與時間","evidence_spans":span(1)}]});
    let reviewed =
        semantic_review::review(&input, serde_json::from_value(checks).unwrap()).unwrap();
    consolidate(&mut input, &reviewed).unwrap();
    let base = row(&input.candidates[0], &doc(), &input, &json!({})).unwrap();
    assert!(base[11].contains("報告須附工程清單"));
    input.candidates[1]
        .event
        .insert("start_time".into(), json!("09:30"));
    assert!(consolidate(&mut input, &reviewed).is_err());
}
