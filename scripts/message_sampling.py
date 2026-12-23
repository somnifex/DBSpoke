"""核对 SRC-08 独立双分区和双队列主题取样前后的服务端快照。"""

import argparse
import json
from pathlib import Path


def unique_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("快照存在重复字段或分区")
        result[key] = value
    return result


def read_snapshot(path, pulsar_topic, rocket_topic):
    data = json.loads(path.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_fields)
    if not isinstance(data, dict):
        raise ValueError("快照必须是 JSON 对象")
    parts = data.get("partitions")
    expected = {f"{pulsar_topic}-partition-{i}" for i in (0, 1)}
    if not isinstance(parts, dict) or set(parts) != expected:
        raise ValueError("Pulsar 预期指定主题的分区 0 和 1")
    for name, stats in parts.items():
        if not isinstance(stats, dict) or stats.get("subscriptions") != {}:
            raise ValueError(f"{name} 订阅统计缺失或存在订阅")
    if data.get("group") != "dbspoke-batch-inspect" or data.get("topic") != rocket_topic:
        raise ValueError("RocketMQ 消费组或主题不符")
    queues = data.get("queues")
    if not isinstance(queues, list) or len(queues) != 2:
        raise ValueError("RocketMQ 需要两条队列记录")
    offsets = {}
    for row in queues:
        if not isinstance(row, dict):
            raise ValueError("RocketMQ 队列记录无效")
        broker, queue, offset = (row.get(k) for k in ("broker", "queueId", "consumerOffset"))
        if not isinstance(broker, str) or not broker.strip() or type(queue) is not int or queue not in (0, 1):
            raise ValueError("RocketMQ Broker 或队列编号无效")
        if type(offset) is not int or offset < 0 or queue in offsets:
            raise ValueError("RocketMQ 消费偏移无效或队列重复")
        offsets[queue] = (broker, offset)
    return offsets


def verify(before, after, pulsar_topic, rocket_topic):
    if before.samefile(after):
        raise ValueError("取样前后需要两个独立的快照文件")
    if not pulsar_topic.startswith("persistent://public/default/") or not pulsar_topic.rsplit("/", 1)[1] or not rocket_topic.strip():
        raise ValueError("请指定验收用例的完整 Pulsar 主题和 RocketMQ 主题")
    snapshots = []
    for path in (before, after):
        try:
            snapshots.append(read_snapshot(path, pulsar_topic, rocket_topic))
        except ValueError as error:
            raise ValueError(f"{path.name} {error}") from error
    for queue in (0, 1):
        if snapshots[0][queue] != snapshots[1][queue]:
            raise ValueError(f"RocketMQ 队列 {queue} 的 Broker 或消费偏移发生变化")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--pulsar-topic", required=True)
    parser.add_argument("--rocket-topic", required=True)
    args = parser.parse_args()
    try:
        verify(args.before, args.after, args.pulsar_topic, args.rocket_topic)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print("快照比对通过，Pulsar 两分区无订阅，RocketMQ 两队列消费偏移未变")
