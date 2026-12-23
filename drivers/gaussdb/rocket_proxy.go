package main

import (
	"bytes"
	"compress/zlib"
	"context"
	"crypto/hmac"
	"crypto/sha1"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/url"
	"slices"
	"strconv"
	"time"

	"github.com/apache/rocketmq-client-go/v2/primitive"
	"github.com/klauspost/compress/zstd"
	"github.com/pierrec/lz4/v4"
	"github.com/tidwall/gjson"
)

const (
	rocketSend      = 10
	rocketPull      = 11
	rocketRoute     = 105
	rocketBodyLimit = 3 * 1024 * 1024
)

type rocketFrame struct {
	Code     int               `json:"code"`
	Language string            `json:"language"`
	Version  int               `json:"version"`
	Opaque   int               `json:"opaque"`
	Flag     int               `json:"flag"`
	Fields   map[string]string `json:"extFields"`
}

func readableQueues(topic string, body []byte) ([]*primitive.MessageQueue, error) {
	// 部分 NameServer 的 brokerAddrs 使用未加引号的数字键，只解析独立的 queueDatas。
	var routes []struct {
		Broker     string `json:"brokerName"`
		Read       int    `json:"readQueueNums"`
		Permission int    `json:"perm"`
	}
	data := gjson.GetBytes(body, "queueDatas")
	if !data.IsArray() || json.Unmarshal([]byte(data.Raw), &routes) != nil {
		return nil, errRocketFrame
	}
	var queues []*primitive.MessageQueue
	for _, route := range routes {
		if route.Broker == "" || route.Read < 0 || route.Read > 1024 {
			return nil, errRocketFrame
		}
		if route.Permission&4 == 0 {
			continue
		}
		for id := 0; id < route.Read; id++ {
			queues = append(queues, &primitive.MessageQueue{BrokerName: route.Broker, Topic: topic, QueueId: id})
		}
	}
	return queues, nil
}

func proxyReceipt(fields map[string]string, broker string, writeCount int) *rocketReceipt {
	receipt := &rocketReceipt{MessageID: fields["msgId"]}
	queue, qErr := strconv.ParseUint(fields["queueId"], 10, 31)
	offset, oErr := strconv.ParseUint(fields["queueOffset"], 10, 63)
	if qErr == nil && oErr == nil && int(queue) < writeCount && (fields["brokerName"] == "" || fields["brokerName"] == broker) {
		receipt.Queue = broker + "/" + strconv.FormatUint(queue, 10)
		receipt.Offset = strconv.FormatUint(offset, 10)
	}
	return receipt
}

func runRocketProxy(ctx context.Context, request target) messageReply {
	proxy, err := url.Parse(request.Proxy)
	if err != nil || proxy.Scheme != "rocketmq" || proxy.Hostname() == "" || proxy.User != nil {
		return messageReply{Code: "CONNECT"}
	}
	port := proxy.Port()
	if port == "" {
		port = "8080"
	}
	address := net.JoinHostPort(proxy.Hostname(), port)
	var replyFields map[string]string
	call := func(code int, fields map[string]string, body []byte) (int, []byte, error) {
		return rocketProxyCall(ctx, address, request.User, request.Password, code, fields, body, &replyFields)
	}
	code, body, err := call(rocketRoute, map[string]string{"topic": request.Topic}, nil)
	if err != nil {
		return messageReply{Code: "CONNECT"}
	}
	var route struct {
		Queues []struct {
			Broker     string `json:"brokerName"`
			Read       int    `json:"readQueueNums"`
			Write      int    `json:"writeQueueNums"`
			Permission int    `json:"perm"`
		} `json:"queueDatas"`
	}
	if code != 0 || json.Unmarshal(body, &route) != nil {
		return messageReply{Code: "TOPIC"}
	}
	var entries []string
	broker := ""
	queueID := -1
	for _, queue := range route.Queues {
		if queue.Broker == "" || queue.Read < 0 || queue.Read > 1024 || queue.Write < 0 || queue.Write > 1024 {
			return messageReply{Code: "TOPIC"}
		}
		if request.Operation == "publish" && queue.Permission&2 != 0 && queue.Write > 0 {
			message := primitive.NewMessage(request.Topic, request.Payload)
			message.WithProperty(primitive.PropertyUniqueClientMessageIdKeyIndex, primitive.CreateUniqID())
			if request.Key != "" {
				message.WithKeys([]string{request.Key})
			}
			if request.Tag != "" {
				message.WithTag(request.Tag)
			}
			code, _, err := call(rocketSend, map[string]string{
				"bname": queue.Broker, "topic": request.Topic, "producerGroup": "dbspoke",
				"defaultTopic": request.Topic, "defaultTopicQueueNums": strconv.Itoa(queue.Write),
				"queueId": "-1", "sysFlag": "0", "flag": "0", "reconsumeTimes": "0", "unitMode": "false", "batch": "false",
				"bornTimestamp": strconv.FormatInt(time.Now().UnixMilli(), 10), "properties": message.MarshallProperties(),
			}, request.Payload)
			if err != nil || code != 0 {
				return messageReply{Code: "UNKNOWN"}
			}
			return messageReply{Receipt: proxyReceipt(replyFields, queue.Broker, queue.Write)}
		}
		if queue.Permission&4 == 0 {
			continue
		}
		for index := 0; index < queue.Read; index++ {
			entry := queue.Broker + "/" + strconv.Itoa(index)
			entries = append(entries, entry)
			if entry == request.Queue {
				broker, queueID = queue.Broker, index
			}
		}
	}
	if request.Operation == "publish" {
		return messageReply{Code: "TOPIC"}
	}
	if request.Operation == "queues" {
		return messageEntries(request, entries)
	}
	start, err := strconv.ParseInt(request.Start, 10, 64)
	if request.Operation != "read" || queueID < 0 || err != nil || start < 0 {
		return messageReply{Code: "QUEUE"}
	}
	// The subscription bit supplies the filter without registering a consumer or committing offsets.
	code, body, err = call(rocketPull, map[string]string{
		"bname": broker, "topic": request.Topic, "consumerGroup": request.Group,
		"queueId": strconv.Itoa(queueID), "queueOffset": request.Start, "maxMsgNums": strconv.Itoa(request.Limit),
		"sysFlag": "4", "commitOffset": "0", "suspendTimeoutMillis": "0", "subscription": "*", "expressionType": "TAG", "subVersion": "0",
	}, nil)
	if err != nil {
		return messageReply{Code: "READ"}
	}
	switch code {
	case 19, 20:
		return messageReply{}
	case 21:
		return messageReply{Code: "OFFSET"}
	case 0:
		messages, err := decodeRocketProxyMessages(body, request.Topic, queueID, start, request.Limit)
		if errors.Is(err, errRocketLimit) {
			return messageReply{Code: "LIMIT"}
		}
		if err == nil {
			return rocketRows(request, messages)
		}
	}
	return messageReply{Code: "READ"}
}

func rocketProxyCall(ctx context.Context, address, user, password string, code int, fields map[string]string, body []byte, replyFields *map[string]string) (int, []byte, error) {
	if user != "" {
		fields["AccessKey"] = user
		keys := make([]string, 0, len(fields))
		for key := range fields {
			keys = append(keys, key)
		}
		slices.Sort(keys)
		signature := hmac.New(sha1.New, []byte(password))
		for _, key := range keys {
			_, _ = io.WriteString(signature, fields[key])
		}
		_, _ = signature.Write(body)
		fields["Signature"] = base64.StdEncoding.EncodeToString(signature.Sum(nil))
	}
	// 453 is the legacy Remoting client version accepted by 5.3.4.
	header, err := json.Marshal(rocketFrame{Code: code, Language: "GO", Version: 453, Opaque: 1, Fields: fields})
	if err != nil {
		return 0, nil, err
	}
	frame := binary.BigEndian.AppendUint32(nil, uint32(4+len(header)+len(body)))
	frame = binary.BigEndian.AppendUint32(frame, uint32(len(header)))
	frame = append(frame, header...)
	frame = append(frame, body...)
	dialer := net.Dialer{Timeout: 4 * time.Second}
	conn, err := dialer.DialContext(ctx, "tcp", address)
	if err != nil {
		return 0, nil, err
	}
	defer conn.Close()
	deadline, _ := ctx.Deadline()
	if err := conn.SetDeadline(deadline); err != nil {
		return 0, nil, err
	}
	if _, err := conn.Write(frame); err != nil {
		return 0, nil, err
	}
	var prefix [8]byte
	if _, err := io.ReadFull(conn, prefix[:]); err != nil {
		return 0, nil, err
	}
	size := binary.BigEndian.Uint32(prefix[:4])
	headerSize := binary.BigEndian.Uint32(prefix[4:])
	if size < 4 || size > 8*1024*1024 || headerSize == 0 || headerSize > 64*1024 || headerSize > size-4 {
		return 0, nil, errRocketFrame
	}
	reply := make([]byte, size-4)
	if _, err := io.ReadFull(conn, reply); err != nil {
		return 0, nil, err
	}
	var response struct {
		Code   *int
		Opaque int
		Flag   int
		Fields json.RawMessage `json:"extFields"`
	}
	if json.Unmarshal(reply[:headerSize], &response) != nil || response.Code == nil || response.Opaque != 1 || response.Flag&1 == 0 {
		return 0, nil, errRocketFrame
	}
	if replyFields != nil {
		*replyFields = nil
		var values map[string]string
		if json.Unmarshal(response.Fields, &values) == nil {
			*replyFields = values
		}
	}
	return *response.Code, reply[headerSize:], nil
}

var errRocketFrame = errors.New("invalid RocketMQ frame")
var errRocketLimit = errors.New("RocketMQ sample exceeds display limit")

func decodeRocketProxyMessages(data []byte, topic string, queueID int, offset int64, limit int) ([]*primitive.MessageExt, error) {
	var messages []*primitive.MessageExt
	remaining := rocketBodyLimit
	for len(data) > 0 {
		if len(data) < 91 || len(messages) == limit {
			return nil, errRocketFrame
		}
		size := int(binary.BigEndian.Uint32(data[:4]))
		if size < 91 || size > len(data) {
			return nil, errRocketFrame
		}
		record := data[:size]
		data = data[size:]
		magic := int32(binary.BigEndian.Uint32(record[4:8]))
		flags := binary.BigEndian.Uint32(record[36:40])
		storeHost := 64
		if flags&primitive.FlagBornHostV6 != 0 {
			storeHost += 12
		}
		addressSize := 4
		if flags&primitive.FlagStoreHostV6 != 0 {
			addressSize = 16
		}
		port := storeHost + addressSize
		bodySize := port + 16
		if bodySize+4 > size {
			return nil, errRocketFrame
		}
		bodyLength := int(binary.BigEndian.Uint32(record[bodySize : bodySize+4]))
		topicAt := bodySize + 4 + bodyLength
		if topicAt >= size {
			return nil, errRocketFrame
		}
		var topicLength int
		switch magic {
		case -626843481:
			topicLength = int(record[topicAt])
			topicAt++
		case -626843477:
			if topicAt+2 > size {
				return nil, errRocketFrame
			}
			topicLength = int(binary.BigEndian.Uint16(record[topicAt : topicAt+2]))
			topicAt += 2
		default:
			return nil, errRocketFrame
		}
		propsAt := topicAt + topicLength
		queueOffset := int64(binary.BigEndian.Uint64(record[20:28]))
		if propsAt+2 > size || string(record[topicAt:propsAt]) != topic || int(binary.BigEndian.Uint32(record[12:16])) != queueID || queueOffset < offset {
			return nil, errRocketFrame
		}
		offset = queueOffset
		if int(binary.BigEndian.Uint16(record[propsAt:propsAt+2])) != size-(propsAt+2) {
			return nil, errRocketFrame
		}
		payload := record[bodySize+4 : bodySize+4+bodyLength]
		remaining -= size - propsAt
		if remaining < 0 {
			return nil, errRocketLimit
		}
		if flags&primitive.FlagCompressed != 0 {
			var err error
			payload, err = decompressRocketBody(payload, (flags>>8)&7, remaining)
			if err != nil {
				return nil, err
			}
		}
		remaining -= len(payload)
		if remaining < 0 {
			return nil, errRocketLimit
		}
		message := &primitive.MessageExt{
			Message:       primitive.Message{Topic: topic, Body: payload},
			QueueOffset:   queueOffset,
			BornTimestamp: int64(binary.BigEndian.Uint64(record[40:48])),
		}
		message.UnmarshalProperties(record[propsAt+2:])
		message.MsgId = message.GetProperty(primitive.PropertyUniqueClientMessageIdKeyIndex)
		if message.MsgId == "" {
			message.MsgId = primitive.CreateMessageId(record[storeHost:port], int32(binary.BigEndian.Uint32(record[port:port+4])), int64(binary.BigEndian.Uint64(record[28:36])))
		}
		messages = append(messages, message)
	}
	return messages, nil
}

func decompressRocketBody(data []byte, compression uint32, limit int) ([]byte, error) {
	source := bytes.NewReader(data)
	var reader io.Reader
	switch compression {
	case 0, 3: // Older producers leave the compression type bits unset for zlib.
		stream, err := zlib.NewReader(source)
		if err != nil {
			return nil, errRocketFrame
		}
		defer stream.Close()
		reader = stream
	case 1:
		reader = lz4.NewReader(source)
	case 2:
		stream, err := zstd.NewReader(source,
			zstd.WithDecoderConcurrency(1),
			zstd.WithDecoderMaxWindow(8*1024*1024),
			zstd.WithDecoderLowmem(true))
		if err != nil {
			return nil, errRocketFrame
		}
		defer stream.Close()
		reader = stream
	default:
		return nil, errRocketFrame
	}
	body, err := io.ReadAll(io.LimitReader(reader, int64(limit)+1))
	if len(body) > limit {
		return nil, errRocketLimit
	}
	if err != nil {
		return nil, errRocketFrame
	}
	return body, nil
}
