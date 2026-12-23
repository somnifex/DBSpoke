"""为首次使用观察创建独立的合成数据和空白记录表，不启动应用或预设权限。"""

import csv
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path


def prepare(directory: Path) -> Path:
    directory.mkdir(exist_ok=True, parents=True)
    folder = Path(tempfile.mkdtemp(prefix="first-use-", dir=directory))
    for name, start in (("订单甲", 101), ("订单乙", 201)):
        with closing(sqlite3.connect(folder / f"{name}.sqlite")) as db, db:
            db.execute("CREATE TABLE orders(id INTEGER PRIMARY KEY, status TEXT, note TEXT)")
            db.execute("CREATE TABLE customers(id INTEGER PRIMARY KEY, phone TEXT, staff_no TEXT)")
            db.executemany(
                "INSERT INTO orders VALUES (?, ?, ?)",
                [(start, "已确认", name), (start + 1, "待处理", name)],
            )
            db.execute("INSERT INTO customers VALUES (1, '模拟号码', '模拟工号')")

    with (folder / "观察记录.csv").open("x", encoding="utf-8-sig", newline="") as output:
        rows = csv.writer(output)
        rows.writerow(["参与者代号", "版本", "系统", "客户端", "任务", "实际路径", "耗时（秒）",
                       "求助次数", "是否误授权", "能否自行恢复", "实际可见范围", "结果"])
        for task in ("首次接入", "仅开放订单编号", "取消批量操作", "恢复读取", "调整默认值并收回访问", "暂停、恢复和撤销"):
            rows.writerow(["", "", "", "", task] + [""] * 7)
    return folder


if __name__ == "__main__":
    print(prepare(Path(__file__).resolve().parents[1] / "target"))
