package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net"
	"strings"
	"testing"
)

func TestConnectionTimeout(t *testing.T) {
	err := &net.OpError{Op: "read", Net: "tcp", Err: context.DeadlineExceeded}
	if code := connectionCode(fmt.Errorf("open session: %w", err)); code != "CONNECT_TIMEOUT" {
		t.Fatalf("unexpected connection error code: %s", code)
	}
	if code := connectionCode(net.ErrClosed); code != "CONNECT" {
		t.Fatalf("unexpected closed connection code: %s", code)
	}
}

func TestGaussConnectionProfile(t *testing.T) {
	profile := target{Host: "::1", Port: 35481, User: "db@user", Password: "test+/?:#", Database: "/team db"}
	config, err := gaussConfig(profile)
	if err != nil {
		t.Fatal("driver rejected the internal connection URL")
	}
	if config.Database != profile.Database || config.User != profile.User || config.Password != profile.Password ||
		config.Host != profile.Host || config.Port != profile.Port || config.TLSConfig != nil || len(config.Fallbacks) != 0 {
		t.Fatal("connection profile changed during parsing")
	}
	profile.TLS = true
	profile.TLSServerName = "db.example.test"
	config, err = gaussConfig(profile)
	if err != nil || config.TLSConfig == nil || config.TLSConfig.InsecureSkipVerify ||
		config.TLSConfig.ServerName != profile.TLSServerName || len(config.Fallbacks) != 0 {
		t.Fatal("expected the original database hostname for certificate verification through SSH")
	}
}

func TestNullAndEmptyText(t *testing.T) {
	encoded, err := json.Marshal([]cell{encode(25, nil), encode(25, []byte{})})
	if err != nil || string(encoded) != `[{"type":"null"},{"type":"text","value":""}]` {
		t.Fatalf("invalid cell encoding: %s", encoded)
	}
}

func TestCancelBelongsToOneRequest(t *testing.T) {
	input := strings.NewReader(`{"sql":"first"}{"cancel":true}{"cancel":true}{"sql":"second"}`)
	requests := make(chan query, 2)
	readRequests(json.NewDecoder(input), requests, nil)
	first, second := <-requests, <-requests
	select {
	case <-first.cancelled:
	default:
		t.Fatal("missing cancellation")
	}
	select {
	case <-second.cancelled:
		t.Fatal("duplicate cancellation or EOF cancelled the next query")
	default:
	}
}

func TestBatchBoundsIncludeRowsAlreadySent(t *testing.T) {
	var output bytes.Buffer
	encoder := json.NewEncoder(&output)
	request := query{Limit: 3, Bytes: 1024, BatchRows: 2, index: 1,
		sendBatch: func(frame response) error { return encoder.Encode(frame) }}
	set := result{Columns: []string{"col"}}
	for _, value := range []string{"a", "b", "c", "d"} {
		appendRow(&set, &request, []cell{{Type: "text", Value: value}})
	}
	var frame response
	if err := json.Unmarshal(output.Bytes(), &frame); err != nil {
		t.Fatal(err)
	}
	if frame.Batch == nil || *frame.Batch != 1 || len(frame.Results) != 1 || len(frame.Results[0].Rows) != 2 || frame.Results[0].Rows[0][0].Value != "a" {
		t.Fatal("unexpected preview")
	}
	if !set.Truncated || set.sent != 2 || len(set.Rows) != 1 || set.Rows[0][0].Value != "c" {
		t.Fatal("expected a single remaining row and a truncated result")
	}
}
