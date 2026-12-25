"""用当前建表脚本生成带正确版本标记、仅缺一项授权结构的工作区。"""

from contextlib import closing
from pathlib import Path
import sqlite3


SCHEMA = Path(__file__).resolve().parents[1] / "crates/core/src/workspace.sql"
UNRECOGNIZED = "无法识别此工作区。请保留原文件"
INCOMPLETE = {
    "rules": "DROP TABLE agent_rules",
    "targets": "DROP TABLE agent_targets",
    "desktop": "DROP TABLE desktop_leases",
    "groups": "DROP TABLE agent_groups",
    "policies": "DROP TABLE agent_scope_policies",
    "requests": "DROP TABLE agent_write_requests",
    "leases": "DROP TABLE agent_write_leases",
    "profile_cleanup": "DROP TRIGGER remove_profile_scope_policy",
    "group_cleanup": "DROP TRIGGER remove_group_scope_policy",
    "group_id": "ALTER TABLE profiles DROP COLUMN group_id",
    "parent_revision": "ALTER TABLE agent_scope_policies DROP COLUMN parent_revision",
    "execution_started_at": "ALTER TABLE agent_write_requests DROP COLUMN execution_started_at",
    "session": "ALTER TABLE agent_write_leases DROP COLUMN session",
}
REFUSALS = (
    ("foreign", UNRECOGNIZED),
    ("previous_version", UNRECOGNIZED),
    ("damaged", "损坏。请保留原文件"),
    *((case, UNRECOGNIZED) for case in INCOMPLETE),
)


def create_fixture(path, case):
    # 限定在调用方新建的空目录内，避免对已有文件执行缺项 SQL。
    path.touch(exist_ok=False)
    if case == "damaged":
        path.write_bytes(b"private_sample invalid workspace")
        return
    with closing(sqlite3.connect(path)) as db:
        if case == "foreign":
            db.execute("CREATE TABLE private_sample(id INTEGER PRIMARY KEY)")
        else:
            for source in (SCHEMA, SCHEMA.with_name('agent.sql'), SCHEMA.with_name('desktop.sql')):
                db.executescript(source.read_text(encoding='utf-8'))
            # 其余结构完整，单独验证格式号不匹配就会拒绝。
            db.execute("PRAGMA user_version=2" if case == "previous_version" else INCOMPLETE[case])
