package main

import (
	"bytes"
	"compress/zlib"
	"encoding/binary"
	"errors"
	"io"
	"testing"

	"github.com/apache/rocketmq-client-go/v2/primitive"
	"github.com/klauspost/compress/zstd"
	"github.com/pierrec/lz4/v4"
)

func TestRocketQueueAndReceipt(t *testing.T) {
	queues, err := readableQueues("orders", []byte(`{"brokerDatas":[{"brokerAddrs":{0:"local"}}],"queueDatas":[{"brokerName":"a","perm":6,"readQueueNums":2,"writeQueueNums":1},{"brokerName":"b","perm":2,"readQueueNums":3,"writeQueueNums":4}]}`))
	if err != nil || len(queues) != 2 || queues[1].BrokerName != "a" || queues[1].QueueId != 1 {
		t.Fatal("read/write routes mixed")
	}
	if directReceipt(&primitive.SendResult{MessageQueue: &primitive.MessageQueue{Topic: "orders", BrokerName: "a"}}, "orders").Queue != "" {
		t.Fatal("SDK zero used")
	}
	for _, fields := range []map[string]string{nil, {"queueId": "0"}, {"queueId": "bad", "queueOffset": "0"}, {"queueId": "2", "queueOffset": "1"}, {"queueId": "1", "queueOffset": "9223372036854775808"}} {
		if proxyReceipt(fields, "a", 2).Queue != "" {
			t.Fatal("invalid route in receipt")
		}
	}
	if got := proxyReceipt(map[string]string{"msgId": "test", "queueId": "0", "queueOffset": "0"}, "a", 2); got.Queue != "a/0" || got.Offset != "0" || got.MessageID != "test" {
		t.Fatal("explicit zero lost")
	}
}

func TestRocketProxyCompressedMessages(t *testing.T) {
	const topic = "fixture"
	body := bytes.Repeat([]byte{0xff, 0x00, 'a'}, 1500)
	for _, codec := range []struct {
		name string
		flag uint32
		open func(io.Writer) (io.WriteCloser, error)
	}{
		{"legacy-zlib", 0, func(w io.Writer) (io.WriteCloser, error) { return zlib.NewWriter(w), nil }},
		{"lz4", 1, func(w io.Writer) (io.WriteCloser, error) { return lz4.NewWriter(w), nil }},
		{"zstd", 2, func(w io.Writer) (io.WriteCloser, error) { return zstd.NewWriter(w) }},
		{"zlib", 3, func(w io.Writer) (io.WriteCloser, error) { return zlib.NewWriter(w), nil }},
	} {
		t.Run(codec.name, func(t *testing.T) {
			var encoded bytes.Buffer
			stream, err := codec.open(&encoded)
			if err != nil {
				t.Fatal(err)
			}
			if _, err := stream.Write(body); err != nil {
				t.Fatal(err)
			}
			if err := stream.Close(); err != nil {
				t.Fatal(err)
			}

			message := primitive.NewMessage(topic, nil).WithKeys([]string{"sample-key"}).WithTag("sample-tag")
			properties := message.MarshallProperties()
			record := make([]byte, 88)
			binary.BigEndian.PutUint32(record[4:8], 0xdaa320a7)
			binary.BigEndian.PutUint32(record[12:16], 2)
			binary.BigEndian.PutUint64(record[20:28], 9)
			binary.BigEndian.PutUint32(record[36:40], primitive.FlagCompressed|codec.flag<<8)
			binary.BigEndian.PutUint32(record[84:88], uint32(encoded.Len()))
			record = append(record, encoded.Bytes()...)
			record = append(record, byte(len(topic)))
			record = append(record, topic...)
			record = binary.BigEndian.AppendUint16(record, uint16(len(properties)))
			record = append(record, properties...)
			binary.BigEndian.PutUint32(record[:4], uint32(len(record)))

			messages, err := decodeRocketProxyMessages(record, topic, 2, 9, 1)
			if err != nil || len(messages) != 1 {
				t.Fatalf("decoded %d messages: %v", len(messages), err)
			}
			got := messages[0]
			if !bytes.Equal(got.Body, body) || got.QueueOffset != 9 || got.GetKeys() != "sample-key" || got.GetTags() != "sample-tag" {
				t.Fatal("decoded message differs from fixture")
			}
			if _, err := decompressRocketBody(encoded.Bytes(), codec.flag, len(body)-1); !errors.Is(err, errRocketLimit) {
				t.Fatalf("oversized payload returned %v", err)
			}
			if _, err := decompressRocketBody(encoded.Bytes()[:3], codec.flag, len(body)); !errors.Is(err, errRocketFrame) {
				t.Fatalf("truncated payload returned %v", err)
			}
		})
	}
}
