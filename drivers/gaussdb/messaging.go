package main

import (
	"context"
	"crypto/tls"
	"encoding/hex"
	"errors"
	"io"
	"net"
	"os"
	"slices"
	"sort"
	"strconv"
	"time"
	"unicode/utf8"

	"github.com/apache/pulsar-client-go/pulsar"
	"github.com/apache/pulsar-client-go/pulsar/log"
	rocket "github.com/apache/rocketmq-client-go/v2"
	"github.com/apache/rocketmq-client-go/v2/admin"
	"github.com/apache/rocketmq-client-go/v2/consumer"
	"github.com/apache/rocketmq-client-go/v2/primitive"
	"github.com/apache/rocketmq-client-go/v2/producer"
	"github.com/apache/rocketmq-client-go/v2/rlog"
	"github.com/sirupsen/logrus"
)

type messageReply struct {
	Code    string           `json:"code"`
	Total   int              `json:"total"`
	Entries []string         `json:"entries"`
	Rows    []map[string]any `json:"rows"`
	Receipt *rocketReceipt   `json:"receipt,omitempty"`
}

type rocketReceipt struct {
	MessageID string `json:"messageId,omitempty"`
	Queue     string `json:"queue,omitempty"`
	Offset    string `json:"offset,omitempty"`
}

func directReceipt(result *primitive.SendResult, topic string) *rocketReceipt {
	receipt := &rocketReceipt{MessageID: result.OffsetMsgID}
	q := result.MessageQueue
	// 该版本 SDK 在字段缺失或解析失败时也可能返回 0。无法确认的值不用于回填。
	if q != nil && q.Topic == topic && q.BrokerName != "" && q.QueueId > 0 && q.QueueId < 1024 && result.QueueOffset > 0 && result.QueueOffset < 1<<63-1 {
		receipt.Queue = q.BrokerName + "/" + strconv.Itoa(q.QueueId)
		receipt.Offset = strconv.FormatInt(result.QueueOffset, 10)
	}
	return receipt
}

func runMessaging(request target) messageReply {
	if request.Limit < 1 || request.Limit > 100 || request.Offset < 0 {
		return messageReply{Code: "INVALID"}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	defer cancel()
	if request.Driver == "pulsar" {
		return runPulsar(ctx, request)
	}
	rlog.SetLogLevel("fatal")
	if request.Proxy != "" && request.Operation != "topics" {
		return runRocketProxy(ctx, request)
	}
	return runRocket(ctx, request)
}

func messageEntries(request target, entries []string) messageReply {
	sort.Strings(entries)
	start := min(len(entries), request.Offset)
	end := min(len(entries), start+request.Limit)
	return messageReply{Total: len(entries), Entries: entries[start:end]}
}

func messagePayload(data []byte) map[string]string {
	if utf8.Valid(data) {
		return map[string]string{"encoding": "utf8", "value": string(data)}
	}
	return map[string]string{"encoding": "hex", "value": hex.EncodeToString(data)}
}

func runPulsar(ctx context.Context, request target) messageReply {
	logger := logrus.New()
	logger.SetOutput(io.Discard)
	options := pulsar.ClientOptions{
		URL: request.Endpoint, ConnectionTimeout: 4 * time.Second, OperationTimeout: 5 * time.Second,
		TLSValidateHostname: true, TLSTrustCertsFilePath: request.CAFile, TLSMinVersion: tls.VersionTLS12,
		Logger: log.NewLoggerWithLogrus(logger),
	}
	if request.Password != "" {
		options.Authentication = pulsar.NewAuthenticationToken(request.Password)
	}
	client, err := pulsar.NewClient(options)
	if err != nil {
		return messageReply{Code: "CONNECT"}
	}
	defer client.Close()
	partitions, err := client.TopicPartitions(request.Topic)
	if err != nil {
		return messageReply{Code: "TOPIC"}
	}
	switch request.Operation {
	case "topics":
		return messageEntries(request, []string{request.Topic})
	case "queues":
		return messageEntries(request, partitions)
	case "read":
		if !slices.Contains(partitions, request.Queue) {
			return messageReply{Code: "QUEUE"}
		}
		start := pulsar.EarliestMessageID()
		if request.Start == "latest" {
			start = pulsar.LatestMessageID()
		}
		reader, err := client.CreateReader(pulsar.ReaderOptions{
			Topic: request.Queue, StartMessageID: start, ReceiverQueueSize: 8,
		})
		if err != nil {
			return messageReply{Code: "READ"}
		}
		defer reader.Close()
		window, cancel := context.WithTimeout(ctx, 3*time.Second)
		defer cancel()
		var rows []map[string]any
		remaining := 3 * 1024 * 1024
		for len(rows) < request.Limit {
			message, err := reader.Next(window)
			if errors.Is(err, context.DeadlineExceeded) {
				break
			}
			if err != nil {
				return messageReply{Code: "READ"}
			}
			remaining -= len(message.Payload()) + len(message.Key()) + 128
			if remaining < 0 {
				return messageReply{Code: "LIMIT"}
			}
			rows = append(rows, map[string]any{
				"topic": message.Topic(), "messageId": message.ID().String(), "key": message.Key(),
				"timestampMs": message.PublishTime().UnixMilli(), "payload": messagePayload(message.Payload()),
			})
		}
		return messageReply{Total: len(rows), Rows: rows}
	case "publish":
		noRetry := uint(0)
		writer, err := client.CreateProducer(pulsar.ProducerOptions{
			Topic: request.Topic, DisableBatching: true, SendTimeout: 5 * time.Second,
			MaxReconnectToBroker: &noRetry,
		})
		if err != nil {
			return messageReply{Code: "PRODUCER"}
		}
		defer writer.Close()
		id, err := writer.Send(ctx, &pulsar.ProducerMessage{Payload: request.Payload, Key: request.Key})
		if err != nil || id == nil {
			return messageReply{Code: "UNKNOWN"}
		}
		return messageReply{}
	default:
		return messageReply{Code: "INVALID"}
	}
}

func runRocket(ctx context.Context, request target) messageReply {
	address := net.JoinHostPort(request.Host, strconv.Itoa(int(request.Port)))
	servers := primitive.NamesrvAddr{address}
	credentials := primitive.Credentials{AccessKey: request.User, SecretKey: request.Password}
	management, err := admin.NewAdmin(admin.WithResolver(primitive.NewPassthroughResolver(servers)), admin.WithCredentials(credentials))
	if err != nil {
		return messageReply{Code: "CONNECT"}
	}
	defer management.Close()
	if request.Operation == "topics" {
		topics, err := management.FetchAllTopicList(ctx)
		if err != nil || topics == nil {
			return messageReply{Code: "CONNECT"}
		}
		return messageEntries(request, topics.TopicList)
	}
	if request.Operation == "publish" {
		queues, err := management.FetchPublishMessageQueues(ctx, request.Topic)
		if err != nil || len(queues) == 0 {
			return messageReply{Code: "TOPIC"}
		}
		writer, err := rocket.NewProducer(producer.WithNameServer(servers), producer.WithCredentials(credentials),
			// Resolve only the selected topic, even when default-topic creation is enabled on the broker.
			producer.WithCreateTopicKey(request.Topic),
			producer.WithRetry(0), producer.WithSendMsgTimeout(5*time.Second))
		if err != nil || writer.Start() != nil {
			return messageReply{Code: "PRODUCER"}
		}
		defer writer.Shutdown()
		message := primitive.NewMessage(request.Topic, request.Payload)
		if request.Tag != "" {
			message.WithTag(request.Tag)
		}
		if request.Key != "" {
			message.WithKeys([]string{request.Key})
		}
		result, err := writer.SendSync(ctx, message)
		if err != nil || result == nil || result.Status != primitive.SendOK {
			return messageReply{Code: "UNKNOWN"}
		}
		return messageReply{Receipt: directReceipt(result, request.Topic)}
	}
	code, body, err := rocketProxyCall(ctx, address, request.User, request.Password, rocketRoute, map[string]string{"topic": request.Topic}, nil, nil)
	if err != nil || code != 0 {
		return messageReply{Code: "TOPIC"}
	}
	queues, err := readableQueues(request.Topic, body)
	if err != nil {
		return messageReply{Code: "TOPIC"}
	}
	entries := make([]string, 0, len(queues))
	var selected *primitive.MessageQueue
	for _, queue := range queues {
		entry := queue.BrokerName + "/" + strconv.Itoa(queue.QueueId)
		entries = append(entries, entry)
		if entry == request.Queue {
			selected = queue
		}
	}
	if request.Operation == "queues" {
		return messageEntries(request, entries)
	}
	start, err := strconv.ParseInt(request.Start, 10, 64)
	if request.Operation != "read" || selected == nil || err != nil || start < 0 {
		return messageReply{Code: "QUEUE"}
	}
	reader, err := rocket.NewPullConsumer(consumer.WithNameServer(servers), consumer.WithCredentials(credentials),
		consumer.WithGroupName(request.Group), consumer.WithInstance("dbspoke-"+strconv.Itoa(os.Getpid())))
	if err != nil || reader.Subscribe(request.Topic, consumer.MessageSelector{}) != nil || reader.Start() != nil {
		return messageReply{Code: "READ"}
	}
	defer reader.Shutdown()
	fetched, err := reader.PullFrom(ctx, selected, start, request.Limit)
	if err != nil || fetched == nil {
		return messageReply{Code: "READ"}
	}
	switch fetched.Status {
	case primitive.PullOffsetIllegal:
		return messageReply{Code: "OFFSET"}
	case primitive.PullFound, primitive.PullNoNewMsg, primitive.PullNoMsgMatched:
	default:
		return messageReply{Code: "READ"}
	}
	return rocketRows(request, fetched.GetMessageExts())
}

func rocketRows(request target, messages []*primitive.MessageExt) messageReply {
	var rows []map[string]any
	remaining := 3 * 1024 * 1024
	for _, message := range messages {
		remaining -= len(message.Body) + len(message.GetKeys()) + len(message.GetTags()) + 128
		if remaining < 0 {
			return messageReply{Code: "LIMIT"}
		}
		rows = append(rows, map[string]any{
			"topic": request.Topic, "queue": request.Queue, "messageId": message.MsgId,
			"offset": strconv.FormatInt(message.QueueOffset, 10), "timestampMs": message.BornTimestamp,
			"key": message.GetKeys(), "tag": message.GetTags(), "payload": messagePayload(message.Body),
		})
	}
	return messageReply{Total: len(rows), Rows: rows}
}
