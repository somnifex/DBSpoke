/// 仅对本测试独立创建的工作区显式开放授予只读查询的能力。
pub fn allow_query_grants(store: &dbspoke_core::Store) {
    let mut policy = store.agent_policy().unwrap();
    policy.settings.default_access = dbspoke_core::agent::policy::Access::Query;
    store
        .change_agent_policy(&policy.settings, policy.revision, true)
        .unwrap();
}
