package main

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/cookiejar"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/apache/thrift/lib/go/thrift"
	hive "github.com/beltran/gohive/hiveserver"
)

func hiveTransport(config target, conf *thrift.TConfiguration) (thrift.TTransport, error) {
	address := net.JoinHostPort(config.Host, strconv.Itoa(int(config.Port)))
	if config.TLS {
		conf.TLSConfig = &tls.Config{MinVersion: tls.VersionTLS12, ServerName: config.Host}
		if config.CAFile != "" {
			pem, err := os.ReadFile(config.CAFile)
			pool := x509.NewCertPool()
			if err != nil || !pool.AppendCertsFromPEM(pem) {
				return nil, errors.New("invalid Hive CA file")
			}
			conf.TLSConfig.RootCAs = pool
		}
	} else if config.Password != "" {
		return nil, errors.New("Hive password requires TLS")
	}
	// Hive's NONE provider still requires a nonempty PLAIN or Basic password.
	if config.Password == "" && config.HiveTransport != "" {
		config.Password = "x"
	}
	if config.HiveTransport == "http" {
		scheme := "http"
		if config.TLS {
			scheme = "https"
		}
		path := config.HiveHttpPath
		if path == "" {
			path = "/cliservice"
		}
		endpoint := url.URL{Scheme: scheme, Host: address, Path: path}
		jar, err := cookiejar.New(nil)
		if err != nil {
			return nil, err
		}
		client := &http.Client{
			Jar: jar, Timeout: conf.SocketTimeout,
			Transport: &http.Transport{
				DialContext:     (&net.Dialer{Timeout: conf.ConnectTimeout}).DialContext,
				TLSClientConfig: conf.TLSConfig,
			},
			CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		}
		transport, err := thrift.NewTHttpClientWithOptions(endpoint.String(), thrift.THttpClientOptions{Client: client})
		if err != nil {
			return nil, err
		}
		transport.(*thrift.THttpClient).SetHeader("Authorization", "Basic "+base64.StdEncoding.EncodeToString([]byte(config.User+":"+config.Password)))
		return transport, nil
	}
	var socket thrift.TTransport = thrift.NewTSocketConf(address, conf)
	if config.TLS {
		socket = thrift.NewTSSLSocketConf(address, conf)
	}
	if err := socket.Open(); err != nil {
		return nil, err
	}
	if config.HiveTransport == "sasl_plain" {
		if err := hivePlainHandshake(socket, config.User, config.Password); err != nil {
			_ = socket.Close()
			return nil, err
		}
		return thrift.NewTFramedTransportConf(socket, conf), nil
	}
	return thrift.NewTBufferedTransport(socket, 4096), nil
}

func hivePlainHandshake(socket thrift.TTransport, user, password string) error {
	const start, ok, complete = 1, 2, 5
	if strings.ContainsRune(user, 0) || strings.ContainsRune(password, 0) || len(user)+len(password) > 65533 {
		return errors.New("invalid Hive SASL credentials")
	}
	for _, frame := range []struct {
		status byte
		body   string
	}{{start, "PLAIN"}, {ok, "\x00" + user + "\x00" + password}} {
		packet := make([]byte, 5, 5+len(frame.body))
		packet[0] = frame.status
		binary.BigEndian.PutUint32(packet[1:], uint32(len(frame.body)))
		if _, err := socket.Write(append(packet, frame.body...)); err != nil {
			return err
		}
		if err := socket.Flush(context.Background()); err != nil {
			return err
		}
	}
	var reply [5]byte
	if _, err := io.ReadFull(socket, reply[:]); err != nil {
		return err
	}
	if reply[0] != complete || binary.BigEndian.Uint32(reply[1:]) != 0 {
		return errors.New("Hive SASL authentication rejected")
	}
	return nil
}

func openHive(config target) (queryRunner, func(), error) {
	conf := &thrift.TConfiguration{ConnectTimeout: 8 * time.Second, SocketTimeout: 30 * time.Second, MaxMessageSize: 16 * 1024 * 1024, MaxFrameSize: 16 * 1024 * 1024}
	transport, err := hiveTransport(config, conf)
	if err != nil {
		return nil, nil, err
	}
	ctx := context.Background()
	client := hive.NewTCLIServiceClientFactory(transport, thrift.NewTBinaryProtocolFactoryConf(conf))
	opened, err := client.OpenSession(ctx, &hive.TOpenSessionReq{
		ClientProtocol: hive.TProtocolVersion_HIVE_CLI_SERVICE_PROTOCOL_V6,
		Username:       &config.User, Password: &config.Password,
		Configuration: map[string]string{"use:database": config.Database},
	})
	if err != nil {
		_ = transport.Close()
		return nil, nil, err
	}
	if hiveStatus(opened.Status) != "" || opened.SessionHandle == nil {
		_ = transport.Close()
		return nil, nil, errors.New("Hive session rejected")
	}
	return func(request query) response {
			return runHive(client, opened.SessionHandle, request)
		}, func() {
			_, _ = client.CloseSession(ctx, &hive.TCloseSessionReq{SessionHandle: opened.SessionHandle})
			_ = transport.Close()
		}, nil
}

func hiveStatus(status *hive.TStatus) string {
	if status != nil {
		switch status.StatusCode {
		case hive.TStatusCode_SUCCESS_STATUS, hive.TStatusCode_SUCCESS_WITH_INFO_STATUS:
			return ""
		default:
			if code := status.GetSqlState(); len(code) == 5 {
				return code
			}
		}
	}
	return "HIVE_ERROR"
}

func runHive(client *hive.TCLIServiceClient, session *hive.TSessionHandle, request query) (reply response) {
	if len(request.Params) != 0 {
		return response{Code: "HIVE_PARAMS"}
	}
	ctx := context.Background()
	started, err := client.ExecuteStatement(ctx, &hive.TExecuteStatementReq{
		SessionHandle: session, Statement: request.SQL, RunAsync: true,
	})
	if err != nil {
		return response{Lost: true}
	}
	if code := hiveStatus(started.Status); code != "" {
		return response{Code: code}
	}
	op := started.OperationHandle
	if op == nil {
		return response{Lost: true}
	}
	defer func() {
		if !reply.Lost {
			if _, err := client.CloseOperation(ctx, &hive.TCloseOperationReq{OperationHandle: op}); err != nil {
				reply.Lost = true
			}
		}
	}()
	var done *hive.TGetOperationStatusResp
	for done == nil {
		select {
		case <-request.cancelled:
			request.cancelled = nil
			if _, err := client.CancelOperation(ctx, &hive.TCancelOperationReq{OperationHandle: op}); err != nil {
				return response{Lost: true}
			}
		default:
		}
		status, err := client.GetOperationStatus(ctx, &hive.TGetOperationStatusReq{OperationHandle: op})
		if err != nil {
			return response{Lost: true}
		}
		if code := hiveStatus(status.Status); code != "" {
			return response{Code: code, Lost: status.OperationState == nil}
		}
		if status.OperationState == nil {
			return response{Lost: true}
		}
		switch *status.OperationState {
		case hive.TOperationState_FINISHED_STATE:
			done = status
		case hive.TOperationState_CANCELED_STATE:
			return response{Code: "57014"}
		case hive.TOperationState_ERROR_STATE, hive.TOperationState_TIMEDOUT_STATE:
			code := status.GetSqlState()
			if len(code) != 5 {
				code = "HIVE_ERROR"
			}
			return response{Code: code}
		case hive.TOperationState_INITIALIZED_STATE, hive.TOperationState_PENDING_STATE, hive.TOperationState_RUNNING_STATE:
			time.Sleep(150 * time.Millisecond)
		default:
			return response{Lost: true}
		}
	}
	set := result{Columns: []string{}, Rows: [][]cell{}}
	hasRows := op.HasResultSet
	if done.HasResultSet != nil {
		hasRows = *done.HasResultSet
	}
	if !hasRows {
		if done.NumModifiedRows != nil && *done.NumModifiedRows >= 0 {
			set.Affected = done.NumModifiedRows
		}
		return response{Results: []result{set}}
	}
	meta, err := client.GetResultSetMetadata(ctx, &hive.TGetResultSetMetadataReq{OperationHandle: op})
	if err != nil {
		return response{Lost: true}
	}
	if code := hiveStatus(meta.Status); code != "" {
		return response{Code: code}
	}
	if meta.Schema == nil {
		return response{Code: "HIVE_FORMAT"}
	}
	for _, column := range meta.Schema.Columns {
		set.Columns = append(set.Columns, column.ColumnName)
	}
	for !set.Truncated {
		fetched, err := client.FetchResults(ctx, &hive.TFetchResultsReq{
			OperationHandle: op, Orientation: hive.TFetchOrientation_FETCH_NEXT,
			MaxRows: int64(min(128, request.Limit-set.sent-len(set.Rows)+1)),
		})
		if err != nil {
			return response{Lost: true}
		}
		if code := hiveStatus(fetched.Status); code != "" {
			return response{Code: code}
		}
		rows, err := hiveRows(fetched.Results, meta.Schema.Columns)
		if err != nil {
			return response{Code: "HIVE_FORMAT"}
		}
		if len(rows) == 0 {
			break
		}
		for _, row := range rows {
			appendRow(&set, &request, row)
			if set.Truncated {
				break
			}
		}
	}
	return response{Results: []result{set}}
}

func hiveRows(rowset *hive.TRowSet, fields []*hive.TColumnDesc) ([][]cell, error) {
	if rowset == nil {
		return nil, errors.New("missing Hive rowset")
	}
	if len(rowset.Columns) == 0 && len(rowset.Rows) == 0 && len(rowset.BinaryColumns) == 0 {
		return nil, nil
	}
	if len(rowset.Columns) != len(fields) || len(rowset.Rows) != 0 || len(rowset.BinaryColumns) != 0 {
		return nil, errors.New("unexpected Hive row format")
	}
	var rows [][]cell
	for col, data := range rowset.Columns {
		var values []cell
		switch {
		case data.BoolVal != nil:
			values = hiveValues(data.BoolVal.Values, data.BoolVal.Nulls, "text")
		case data.ByteVal != nil:
			values = hiveValues(data.ByteVal.Values, data.ByteVal.Nulls, "integer")
		case data.I16Val != nil:
			values = hiveValues(data.I16Val.Values, data.I16Val.Nulls, "integer")
		case data.I32Val != nil:
			values = hiveValues(data.I32Val.Values, data.I32Val.Nulls, "integer")
		case data.I64Val != nil:
			values = hiveValues(data.I64Val.Values, data.I64Val.Nulls, "integer")
		case data.DoubleVal != nil:
			values = hiveValues(data.DoubleVal.Values, data.DoubleVal.Nulls, "real")
		case data.StringVal != nil:
			kind := "text"
			if dtype := fields[col].TypeDesc; dtype != nil && len(dtype.Types) > 0 {
				if primitive := dtype.Types[0].PrimitiveEntry; primitive != nil && primitive.Type == hive.TTypeId_DECIMAL_TYPE {
					kind = "decimal"
				}
			}
			values = hiveValues(data.StringVal.Values, data.StringVal.Nulls, kind)
		case data.BinaryVal != nil:
			values = hiveValues(data.BinaryVal.Values, data.BinaryVal.Nulls, "blob")
		default:
			return nil, errors.New("missing Hive column values")
		}
		if col == 0 {
			rows = make([][]cell, len(values))
		}
		if len(values) != len(rows) {
			return nil, errors.New("inconsistent Hive row count")
		}
		for index, value := range values {
			rows[index] = append(rows[index], value)
		}
	}
	return rows, nil
}

func hiveValues[T any](values []T, nulls []byte, kind string) []cell {
	result := make([]cell, len(values))
	for index, value := range values {
		if index/8 < len(nulls) && nulls[index/8]&(1<<uint(index%8)) != 0 {
			result[index] = cell{Type: "null"}
			continue
		}
		switch value := any(value).(type) {
		case []byte:
			result[index] = cell{Type: kind, Value: "0x" + hex.EncodeToString(value)}
		case float64:
			text := strconv.FormatFloat(value, 'g', -1, 64)
			if strings.ContainsAny(text, "IN") {
				result[index] = cell{Type: "text", Value: text}
			} else {
				result[index] = cell{Type: kind, Value: text}
			}
		default:
			result[index] = cell{Type: kind, Value: fmt.Sprint(value)}
		}
	}
	return result
}
