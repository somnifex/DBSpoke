package main

import (
	"bufio"
	"context"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/HuaweiCloudDeveloper/gaussdb-go/gaussdbconn"
	"github.com/HuaweiCloudDeveloper/gaussdb-go/gaussdbconn/ctxwatch"
)

type target struct {
	Driver, Host, Database, User, Password, CAFile            string
	TLSServerName                                             string
	HiveTransport, HiveHttpPath                               string
	Endpoint, Operation, Topic, Queue, Start, Key, Tag, Group string
	Proxy                                                     string
	Payload                                                   []byte
	Offset, Limit                                             int
	Port                                                      uint16
	TLS                                                       bool
}

type cell struct {
	Type  string `json:"type"`
	Value string `json:"value"`
}

// Rust 的 Cell::Null 没有 value 字段，空字符串则必须保留 value。
func (c cell) MarshalJSON() ([]byte, error) {
	if c.Type == "null" {
		return []byte(`{"type":"null"}`), nil
	}
	type wireCell cell
	return json.Marshal(wireCell(c))
}

type query struct {
	SQL          string
	Params       []cell
	Limit, Bytes int
	ReadRows     bool `json:"read_rows"`
	BatchRows    int  `json:"batch_rows"`
	Cancel       bool
	cancelled    <-chan struct{}
	sendBatch    func(response) error
	index        int
}

type result struct {
	Columns   []string `json:"columns"`
	Rows      [][]cell `json:"rows"`
	Affected  *int64   `json:"affected"`
	Truncated bool     `json:"truncated"`
	sent      int
}

type response struct {
	Results     []result `json:"results"`
	Batch       *int     `json:"batch,omitempty"`
	Completed   *int     `json:"completed,omitempty"`
	Truncated   bool     `json:"truncated"`
	Transaction int      `json:"transaction"`
	Code        string   `json:"code"`
	Lost        bool     `json:"lost"`
}

func main() {
	// Use the connection profile instead of inherited driver settings.
	for _, variable := range os.Environ() {
		name, _, _ := strings.Cut(variable, "=")
		if strings.HasPrefix(strings.ToUpper(name), "GAUSSDB_") {
			_ = os.Unsetenv(name)
		}
	}
	input := json.NewDecoder(bufio.NewReader(os.Stdin))
	output := json.NewEncoder(os.Stdout)
	var config target
	if input.Decode(&config) != nil {
		return
	}
	if config.Driver == "pulsar" || config.Driver == "rocketmq" {
		_ = output.Encode(runMessaging(config))
		return
	}
	run, closeConnection, err := open(config)
	if err != nil {
		_ = output.Encode(response{Code: connectionCode(err)})
		return
	}
	defer closeConnection()
	if output.Encode(response{}) != nil {
		return
	}
	requests := make(chan query)
	stop := make(chan struct{})
	defer close(stop)
	go readRequests(input, requests, stop)
	for request := range requests {
		if request.BatchRows > 0 {
			request.sendBatch = func(frame response) error { return output.Encode(frame) }
		}
		reply := run(request)
		if output.Encode(reply) != nil || reply.Lost {
			return
		}
	}
}

// 仅传递错误分类。驱动的原始连接错误可能包含地址、账号和证书详情。
func connectionCode(err error) string {
	var server *gaussdbconn.GaussdbError
	var hostname x509.HostnameError
	var authority x509.UnknownAuthorityError
	var invalid x509.CertificateInvalidError
	var networkError net.Error
	switch {
	case errors.As(err, &server):
		return server.Code
	case errors.As(err, &hostname):
		return "TLS_HOSTNAME"
	case errors.As(err, &authority):
		return "TLS_AUTHORITY"
	case errors.As(err, &invalid):
		if invalid.Reason == x509.Expired {
			return "TLS_VALIDITY"
		}
		return "TLS_INVALID"
	case errors.As(err, &networkError) && networkError.Timeout():
		return "CONNECT_TIMEOUT"
	default:
		return "CONNECT"
	}
}

// 取消只对上一条请求生效。后续语句及输入结束都不是取消信号。
func readRequests(input *json.Decoder, requests chan<- query, stop <-chan struct{}) {
	defer close(requests)
	var cancel chan struct{}
	for {
		var request query
		if input.Decode(&request) != nil {
			return
		}
		if request.Cancel {
			if cancel != nil {
				close(cancel)
				cancel = nil
			}
			continue
		}
		cancel = make(chan struct{})
		request.cancelled = cancel
		select {
		case requests <- request:
		case <-stop:
			return
		}
	}
}

type queryRunner func(query) response

func open(config target) (queryRunner, func(), error) {
	switch config.Driver {
	case "hive":
		return openHive(config)
	case "iris", "cache":
		return openIRIS(config)
	case "", "gaussdb", "gbase8c", "opengauss", "vastbase":
		conn, err := connect(config)
		if err != nil {
			return nil, nil, err
		}
		return func(request query) response { return runGauss(conn, request) },
			func() { _ = conn.Close(context.Background()) }, nil
	default:
		return nil, nil, errors.New("unsupported driver")
	}
}

func appendRow(set *result, request *query, row []cell) {
	if set.sent+len(set.Rows) >= request.Limit {
		set.Truncated = true
		return
	}
	for _, value := range row {
		request.Bytes -= len(value.Value) + 16
	}
	if request.Bytes < 0 {
		set.Truncated = true
		return
	}
	set.Rows = append(set.Rows, row)
	if len(set.Rows) == request.BatchRows {
		set.flush(request)
	}
}

// 已发送的行由 Rust 按结果集累积，终态只携带余行和元数据。
func (set *result) flush(request *query) {
	if request.sendBatch == nil || len(set.Rows) == 0 {
		return
	}
	if request.sendBatch(response{Batch: &request.index, Results: []result{*set}}) != nil {
		set.Truncated = true
		return
	}
	set.sent += len(set.Rows)
	set.Rows = set.Rows[:0]
}

func connect(target target) (*gaussdbconn.GaussdbConn, error) {
	config, err := gaussConfig(target)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	return gaussdbconn.ConnectConfig(ctx, config)
}

func gaussConfig(target target) (*gaussdbconn.Config, error) {
	if strings.Contains(target.Host, ",") {
		return nil, errors.New("expected one database host")
	}
	uri := url.URL{Scheme: "gaussdb", Host: net.JoinHostPort(target.Host, strconv.Itoa(int(target.Port))),
		User: url.UserPassword(target.User, target.Password)}
	settings := url.Values{
		"dbname":  {target.Database},
		"sslmode": {"disable"}, "connect_timeout": {"10"}, "client_encoding": {"UTF8"},
		"passfile": {""}, "sslcert": {""}, "sslkey": {""}, "sslrootcert": {""},
	}
	if target.TLS {
		settings.Set("sslmode", "verify-full")
		settings.Set("sslrootcert", "system")
		if target.CAFile != "" {
			settings.Set("sslrootcert", target.CAFile)
		}
	}
	uri.RawQuery = settings.Encode()
	config, err := gaussdbconn.ParseConfig(uri.String())
	if err != nil {
		return nil, err
	}
	// SSH 转发的拨号地址是回环地址，证书仍须匹配原数据库主机。
	if config.TLSConfig != nil && target.TLSServerName != "" {
		config.TLSConfig.ServerName = target.TLSServerName
	}
	config.BuildContextWatcherHandler = func(conn *gaussdbconn.GaussdbConn) ctxwatch.Handler {
		return &gaussdbconn.CancelRequestContextWatcherHandler{Conn: conn, DeadlineDelay: 3 * time.Second}
	}
	return config, nil
}

func runGauss(conn *gaussdbconn.GaussdbConn, request query) response {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan response, 1)
	go func() { done <- execute(ctx, conn, request) }()
	select {
	case reply := <-done:
		return reply
	case <-request.cancelled:
		cancel()
		// 先等服务端终态，避免把迟到的取消回执交给下一条语句。
		return <-done
	}
}

func execute(ctx context.Context, conn *gaussdbconn.GaussdbConn, request query) response {
	reply := response{Results: []result{}}
	var err error
	if len(request.Params) > 0 {
		params := make([][]byte, len(request.Params))
		for index, param := range request.Params {
			if param.Type == "null" {
				continue
			}
			if param.Type == "blob" {
				params[index] = []byte("\\x" + strings.TrimPrefix(param.Value, "0x"))
			} else {
				params[index] = []byte(param.Value)
			}
		}
		var set result
		set, err = collect(conn.ExecParams(ctx, request.SQL, params, nil, nil, nil), &request, true)
		reply.Results = append(reply.Results, set)
	} else {
		reader := conn.Exec(ctx, request.SQL)
		completed := 0
		for reader.NextResult() {
			display := len(reply.Results) < 64
			var set result
			request.index = completed
			set, err = collect(reader.ResultReader(), &request, display)
			if err != nil {
				break
			}
			completed++
			if display {
				set.flush(&request)
				reply.Results = append(reply.Results, set)
			} else {
				reply.Truncated = true
			}
		}
		reply.Completed = &completed
		if closeErr := reader.Close(); err == nil {
			err = closeErr
		}
	}
	reply.Lost = conn.IsClosed()
	switch conn.TxStatus() {
	case 'T':
		reply.Transaction = 1
	case 'E':
		reply.Transaction = -1
	}
	if err != nil {
		var server *gaussdbconn.GaussdbError
		if errors.As(err, &server) {
			reply.Code = server.Code
		} else {
			reply.Code = "IO"
			reply.Lost = true
		}
	}
	return reply
}

func collect(reader *gaussdbconn.ResultReader, request *query, display bool) (result, error) {
	fields := reader.FieldDescriptions()
	set := result{Columns: []string{}, Rows: [][]cell{}}
	for _, field := range fields {
		set.Columns = append(set.Columns, field.Name)
	}
	for display && !set.Truncated && reader.NextRow() {
		row := make([]cell, 0, len(fields))
		remaining := request.Bytes
		for index, value := range reader.Values() {
			converted := encode(fields[index].DataTypeOID, value)
			remaining -= len(converted.Value) + 16
			if remaining < 0 {
				set.Truncated = true
				break
			}
			row = append(row, converted)
		}
		if !set.Truncated {
			appendRow(&set, request, row)
		}
	}
	tag, err := reader.Close()
	if len(fields) == 0 && tag.String() != "" {
		affected := tag.RowsAffected()
		set.Affected = &affected
	}
	return set, err
}

func encode(oid uint32, value []byte) cell {
	if value == nil {
		return cell{Type: "null"}
	}
	text := string(value)
	kind := "text"
	switch oid {
	case 20, 21, 23, 26:
		kind = "integer"
	case 700, 701:
		kind = "real"
	case 1700:
		kind = "decimal"
	case 17:
		if raw, ok := strings.CutPrefix(text, "\\x"); ok {
			return cell{Type: "blob", Value: "0x" + raw}
		}
		return cell{Type: "blob", Value: "0x" + hex.EncodeToString(value)}
	}
	return cell{Type: kind, Value: text}
}
