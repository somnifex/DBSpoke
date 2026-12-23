use dbspoke_core::{ADAPTERS, AdapterId};
use std::collections::BTreeMap;

fn permission(enabled: bool, by_name: bool) -> &'static str {
    match (enabled, by_name) {
        (false, _) => "关",
        (true, true) => "开（名称）",
        (true, false) => "开",
    }
}

#[test]
fn documented_mcp_permissions_match_registered_adapters() {
    let report = include_str!("../../../docs/v1.0/mcp-capabilities.md");
    let (_, table) = report
        .split_once("| 来源 ID | 结构开关 | 查询开关 |")
        .unwrap();
    let mut rows = BTreeMap::new();
    for line in table
        .lines()
        .skip(2)
        .take_while(|line| line.starts_with('|'))
    {
        let mut cells = line.split('|').skip(1).map(str::trim);
        let id = cells.next().unwrap();
        let flags = (cells.next().unwrap(), cells.next().unwrap());
        assert!(rows.insert(id, flags).is_none(), "重复来源 {id}");
    }
    assert_eq!(rows.remove("custom"), Some(("随目标", "随目标")));
    for adapter in ADAPTERS {
        if adapter.id == AdapterId::OceanbaseOracle {
            assert!(!adapter.agent_structure && !adapter.agent_query);
            continue;
        }
        let id = serde_json::to_value(adapter.id).unwrap();
        let id = id.as_str().unwrap();
        let structure = permission(adapter.agent_structure, adapter.agent_structure_by_name);
        let query = if adapter.id == AdapterId::Influxdb {
            // 只有连接版本确定为 3 Core 后，Profile::adapter 才允许按名查询。
            assert!(!adapter.agent_query);
            "仅 3 Core（名称）"
        } else {
            permission(adapter.agent_query, adapter.agent_query_by_name)
        };
        assert_eq!(rows.remove(id), Some((structure, query)), "{id}");
    }
    assert!(rows.is_empty(), "缺少 Rust 适配器 {rows:?}");
}
