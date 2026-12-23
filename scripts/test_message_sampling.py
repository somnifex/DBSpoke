"""使用独立的本地快照检查消息取样验收中的误判。"""

import json
from pathlib import Path
import tempfile
import unittest

from message_sampling import verify


class SamplingTest(unittest.TestCase):
    def setUp(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.before, self.after = directory / "before.json", directory / "after.json"
        self.topic = "persistent://public/default/test"
        self.data = {
            "partitions": {f"{self.topic}-partition-{i}": {"subscriptions": {}} for i in (0, 1)},
            "group": "dbspoke-batch-inspect",
            "topic": "sample",
            "queues": [{"queueId": i, "broker": "broker-a", "consumerOffset": i * 7} for i in (0, 1)],
        }
        self.before.write_text(json.dumps(self.data), encoding="utf-8")

    def check(self):
        self.after.write_text(json.dumps(self.data), encoding="utf-8")
        verify(self.before, self.after, self.topic, "sample")

    def test_consumer_offsets_independent_of_order_and_broker_offset(self):
        self.data["queues"].reverse()
        self.data["queues"][0]["brokerOffset"] = 12
        self.check()

    def test_partition_missing_or_subscription_left(self):
        parts = self.data["partitions"]
        key = f"{self.topic}-partition-0"
        parts.pop(key)
        with self.assertRaisesRegex(ValueError, "分区"):
            self.check()
        for stats in ({}, {"subscriptions": {"reader": {}}}):
            parts[key] = stats
            with self.assertRaisesRegex(ValueError, "订阅"):
                self.check()

    def test_wrong_topic_or_group(self):
        for name in ("topic", "group"):
            original = self.data[name]
            self.data[name] = "other"
            with self.assertRaisesRegex(ValueError, "主题"):
                self.check()
            self.data[name] = original

    def test_invalid_or_moved_queue(self):
        rows = self.data["queues"]
        original = rows[0]
        for change in ({"queueId": 1}, {"broker": "broker-b"}, {"consumerOffset": 1},
                       {"consumerOffset": False}, {"consumerOffset": -1}, {"consumerOffset": None}):
            rows[0] = {**original, **change}
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "RocketMQ"):
                self.check()
        rows.pop(0)
        with self.assertRaisesRegex(ValueError, "两条"):
            self.check()

    def test_invalid_baseline_and_reused_file(self):
        with self.assertRaisesRegex(ValueError, "独立"):
            verify(self.before, self.before, self.topic, "sample")
        self.before.write_text('{"partitions": {}, "partitions": {}}', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "before.json.*重复"):
            self.check()
