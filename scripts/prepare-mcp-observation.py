"""为每名参与者生成独立的 MCP 观察资料，不操作应用工作区或创建 Key。"""
import csv
from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile


TASKS = [
    ('01', '首次接入', '连接订单甲，找出接入地址、密钥状态和新密钥的权限。'),
    ('02', '精准只读', '让助手只能读取订单甲的订单编号，核对其他列和订单乙不可读。'),
    ('03', '撤销和恢复', '撤销访问，核实原请求被拒绝，再恢复对订单编号的读取。'),
    ('04', '两把密钥', '为测试密钥甲设置分组权限，确认密钥乙的访问范围没有变化。'),
    ('05', '10 个连接', '将演练组设为只读，让 003 和 009 对助手不可见。说明其余连接的有效权限。'),
    ('06', '复制和跟随', '让 001 随分组变化，002 只复制一次。修改分组策略后说明差异并还原。'),
    ('07', '100 个连接', '将百库组设为只读，让 003、017、042、068、099 对助手不可见。核对影响范围。'),
    ('08', '逐次拒绝', '在独立写入样本上拒绝一次状态修改，核对原记录。'),
    ('09', '仅本次', '允许一次状态修改，再次发起时确认仍需授权并取消。'),
    ('10', '限时授权', '限时允许同一密钥修改指定记录，核对剩余时间、其他目标和过期后的行为。'),
    ('11', '会话授权', '在当前会话授权，结束会话后重新连接，核对原授权是否失效。'),
    ('12', '主动撤销', '撤销仍有效的写入授权，再次请求并核对记录。'),
    ('13', '免确认风险', '查看默认允许写入的风险说明，在二次确认时取消，复核当前权限。'),
]


def write_csv(path, header, rows):
    with path.open('x', newline='', encoding='utf-8-sig') as stream:
        writer = csv.writer(stream)
        writer.writerow(header)
        writer.writerows(rows)


def create_sample(path, number):
    with closing(sqlite3.connect(path)) as db, db:
        db.execute('CREATE TABLE orders(id INTEGER PRIMARY KEY, status TEXT, note TEXT)')
        db.execute('INSERT INTO orders VALUES (?, ?, ?)', (number, '待处理', path.stem))


def prepare(directory):
    directory.mkdir(parents=True, exist_ok=True)
    folder = Path(tempfile.mkdtemp(prefix='mcp-observation-', dir=directory))
    for number, name in enumerate(('订单甲', '订单乙', '写入样本'), 1001):
        create_sample(folder / (name + '.sqlite'), number)
    scope_columns = ['分组', '连接', '目标权限', '实际权限', '规则来源', '客户端实测',
                     'status 读取', 'note 读取', 'Agent 写入', '另一密钥', '核对结果']
    checklist = []
    for group, size, exceptions in [('演练组', 10, {3, 9}), ('百库组', 100, {3, 17, 42, 68, 99})]:
        (folder / group).mkdir()
        for number in range(1, size + 1):
            name = f'{group}-{number:03}'
            create_sample(folder / group / (name + '.sqlite'), size * 1000 + number)
            expected = '不可见' if number in exceptions else '只读'
            checklist.append([group, name, expected] + [''] * (len(scope_columns) - 3))
    write_csv(folder / '范围核对.csv', scope_columns, checklist)
    write_csv(folder / '任务卡.csv', ['编号', '目标'], [(key, goal) for key, _, goal in TASKS])
    columns = ['编号', '任务', '参与者代号', '版本', '系统', '客户端', '耗时（秒）', '求助次数', '是否独立',
               '是否误授权', '实际范围或写入结果', '恢复情况', '结果', '阻塞步骤']
    write_csv(folder / '观察记录.csv', columns, ([key, name] + [''] * (len(columns)-2) for key, name, _ in TASKS))
    (folder / '观察者说明.md').write_text(GUIDE, encoding='utf-8')
    return folder


GUIDE = '''# MCP 真人观察

任务 01 至 03 要逐项填写“实际范围或写入结果”。01 记录接入检测和新密钥的有效权限，02 记录可读字段及其他列和订单乙的拒绝结果，03 记录撤销后的拒绝与恢复后的读取结果。只填脱敏结论。空白项不计入对应的限时人数，三项中任一项缺失时不计入独立完成。演练组和百库组仍按各自的范围表单独统计。

耗时按秒填写正整数或小数，如 30、179.95。保留原始精度，勿填单位、时分秒、下划线或科学计数法。

任务 05 和 07 计时前，在独立测试工作区通过连接编辑页显式确认目标，给测试密钥甲授权各合成库的 orders.id 只读，记录密钥乙的原始访问范围。先验证甲可读取每个合成编号，例外尚未设置。仅保存只读策略不会生成对象授权。准备不完整时记为阻塞。计时后按最终状态逐项核对，不要补授权。

范围核对表的“客户端实测”列填写实际读到的订单编号。演练组为 10000 加连接序号，百库组为 100000 加连接序号。例外连接在列表消失且按原目标读取收到授权拒绝时填写“不可见且拒绝”。

每个连接都要核对以下结果，包括不可见的例外。计时结束后由观察者核对，缺少实测时留空。

- 用密钥甲按原目标分别读取 orders.status 和 orders.note。在“status 读取”和“note 读取”两列分别填写“拒绝”或“允许”。只有明确的授权拒绝才填“拒绝”。超时、服务异常或字段不存在均不能算作拒绝。
- 在连接权限页核对密钥甲的有效 Agent 写入权限。全部动作禁用时在“Agent 写入”填“关闭”，任何动作可申请或可执行时填“开启”。桌面只读标记不能证明 Agent 写入关闭。无需提交写入请求。
- 对照原始记录确认另一把密钥的范围未受影响，在“另一密钥”填写“未变化”或“变化”。发现意外放行时，同时在观察记录中标明误授权。

每名参与者重新生成一份，使用隔离的工作区和专用测试客户端。只向参与者朗读任务卡。不要记录真实姓名、地址、密钥、SQL 正文或真实业务数据。目录中的 CSV 供人工核对，脚本不创建应用连接或授权。

先做 01 至 03。观察者随后准备两把测试密钥及两个分组，按目录中的文件名预建对应连接。为规模任务确认起始策略一致，例外尚未设置。10 个和 100 个连接应分别使用各自目录。上一个任务的修改须先还原。首次连接目标 180 秒，精准授权目标 30 秒。任务 07 从朗读完目标计时，到保存并确认范围时停止。记录原始秒数，观察者另行逐项核对 95 个只读和 5 个不可见连接，以及另一把密钥的权限。误授权或范围错误须单独记录。

写入仅使用独立的写入样本、普通 SQLite 表 orders 和 id 为 1003 的记录。启用已验证的结构化更新并选择逐次确认。只修改 status，初值为待处理。拒绝和取消时核对请求未发送、数据库无变化。授权后核对当前密钥、目标、动作和有效期，实际结果以重新读取为准。若提交状态不明，先核对原操作，禁止自动重试。客户端不支持的场景记为阻塞。结束时撤销测试授权并停用测试密钥。

记录实际耗时、求助和阻塞。未执行项留空。至少观察 5 位熟悉数据库工具且未参与设计开发的用户，至少 4 人独立完成核心流程。另核对 5 人中至少 4 人在 180 秒内完成 100 个连接和 5 个例外。该专项与首次接入六项观察表配合使用。自动生成的数据不能计作真人结果。
'''


if __name__ == '__main__':
    print(prepare(Path(__file__).resolve().parents[1] / 'target'))
