package main

import (
	"encoding/hex"
	"encoding/json"
	"slices"
	"testing"

	"github.com/apache/rocketmq-client-go/v2/primitive"
)

func TestMessagePayloadRoundTrip(t *testing.T) {
	for _, tc := range []struct {
		body     string
		encoding string
	}{
		{"", "utf8"},
		{"订单\x00\n\"42\"", "utf8"},
		{"\xff\x00a", "hex"},
		{"\xe4\xb8", "hex"},
	} {
		wire, err := json.Marshal(messagePayload([]byte(tc.body)))
		if err != nil {
			t.Fatal(err)
		}
		var payload struct{ Encoding, Value string }
		if err := json.Unmarshal(wire, &payload); err != nil {
			t.Fatal(err)
		}
		if payload.Encoding != tc.encoding {
			t.Fatalf("%q: encoding = %q", tc.body, payload.Encoding)
		}
		got := payload.Value
		if payload.Encoding == "hex" {
			data, err := hex.DecodeString(got)
			if err != nil {
				t.Fatal(err)
			}
			got = string(data)
		}
		if got != tc.body {
			t.Fatalf("%q: decoded %q", tc.body, got)
		}
	}
}

func TestMessageCatalogPages(t *testing.T) {
	for _, tc := range []struct {
		offset int
		want   []string
	}{
		{0, []string{"a/0", "a/1"}},
		{2, []string{"b/0"}},
		{3, nil},
		{99, nil},
	} {
		page := messageEntries(target{Offset: tc.offset, Limit: 2}, []string{"b/0", "a/1", "a/0"})
		if page.Total != 3 || !slices.Equal(page.Entries, tc.want) {
			t.Fatalf("offset %d: total %d, entries %v", tc.offset, page.Total, page.Entries)
		}
	}
}

func TestMessageInvalidSampleBounds(t *testing.T) {
	for _, driver := range []string{"pulsar", "rocketmq"} {
		for _, req := range []target{{Limit: 0}, {Limit: 101}, {Limit: 1, Offset: -1}} {
			req.Driver, req.Operation = driver, "read"
			if reply := runMessaging(req); reply.Code != "INVALID" || len(reply.Rows) != 0 {
				t.Fatalf("%s: limit %d, offset %d: code %q, rows %d", driver, req.Limit, req.Offset, reply.Code, len(reply.Rows))
			}
		}
	}
}

func TestRocketSampleBudgetDoesNotReturnPartialRows(t *testing.T) {
	req := target{Topic: "orders", Queue: "a/0", Limit: 2}
	record := func(body []byte) *primitive.MessageExt {
		msg := &primitive.MessageExt{}
		msg.Topic = req.Topic
		msg.Body = body
		msg.WithKeys([]string{"k"}).WithTag("t")
		return msg
	}
	first := record([]byte("a"))
	rest := make([]byte, 3*1024*1024-2*(128+2)-1)
	reply := rocketRows(req, []*primitive.MessageExt{first, record(rest)})
	if reply.Code != "" || reply.Total != 2 || len(reply.Rows) != 2 {
		t.Fatalf("at limit: code %q, total %d", reply.Code, reply.Total)
	}
	reply = rocketRows(req, []*primitive.MessageExt{first, record(append(rest, 0))})
	if reply.Code != "LIMIT" || reply.Total != 0 || len(reply.Rows) != 0 {
		t.Fatalf("over limit: code %q, total %d, rows %d", reply.Code, reply.Total, len(reply.Rows))
	}
}
