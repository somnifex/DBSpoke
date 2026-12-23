package main

import (
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net"
	"strconv"
	"strings"
	"time"

	iris "github.com/caretdev/go-irisnative/src/connection"
)

func openIRIS(config target) (queryRunner, func(), error) {
	dialer := net.Dialer{Timeout: 8 * time.Second}
	address := net.JoinHostPort(config.Host, strconv.Itoa(int(config.Port)))
	socket, err := dialer.Dial("tcp", address)
	if err != nil {
		return nil, nil, err
	}
	if err := socket.SetDeadline(time.Now().Add(10 * time.Second)); err != nil {
		_ = socket.Close()
		return nil, nil, err
	}
	conn, err := iris.ConnectOn(socket, config.Database, config.User, config.Password)
	if err != nil {
		return nil, nil, err
	}
	conn.SetQueryTimeout(60 * time.Second)
	active := false
	run := func(request query) response {
		if err := socket.SetDeadline(time.Now().Add(60 * time.Second)); err != nil {
			return response{Lost: true}
		}
		set, err := runIRIS(&conn, &active, request)
		reply := response{Results: []result{set}}
		if active {
			reply.Transaction = 1
		}
		if err != nil {
			var sql *iris.SQLError
			if errors.As(err, &sql) {
				reply.Code = "IRIS_SQL:" + strconv.FormatInt(int64(sql.SQLCode), 10)
			} else {
				reply.Lost = true
			}
		}
		return reply
	}
	return run, conn.Disconnect, nil
}

func runIRIS(conn *iris.Connection, active *bool, request query) (result, error) {
	set := result{Columns: []string{}, Rows: [][]cell{}}
	command := strings.TrimSpace(strings.TrimSuffix(strings.TrimSpace(request.SQL), ";"))
	switch strings.ToUpper(command) {
	case "BEGIN", "START TRANSACTION":
		command = "START TRANSACTION"
	case "COMMIT", "ROLLBACK":
		command = strings.ToUpper(command)
	}
	args := make([]any, len(request.Params))
	for index, param := range request.Params {
		switch param.Type {
		case "null":
			args[index] = nil
		case "blob":
			blob, err := hex.DecodeString(strings.TrimPrefix(param.Value, "0x"))
			if err != nil {
				return set, err
			}
			args[index] = blob
		default:
			args[index] = param.Value
		}
	}
	if !request.ReadRows {
		outcome, err := conn.DirectUpdate(command, args...)
		if err != nil {
			return set, err
		}
		switch command {
		case "START TRANSACTION":
			*active = true
		case "COMMIT", "ROLLBACK":
			*active = false
		}
		affected, err := outcome.RowsAffected()
		if err == nil {
			set.Affected = &affected
		}
		return set, err
	}
	rows, err := conn.DirectQuery(command, args...)
	if err != nil {
		return set, err
	}
	for _, field := range rows.Columns() {
		set.Columns = append(set.Columns, field.Name())
	}
	for !set.Truncated {
		record, err := rows.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return set, err
		}
		row := make([]cell, len(record))
		for index, value := range record {
			row[index] = irisCell(value)
		}
		appendRow(&set, &request, row)
	}
	return set, nil
}

func irisCell(value any) cell {
	switch value := value.(type) {
	case nil:
		return cell{Type: "null"}
	case int, int8, int16, int32, int64:
		return cell{Type: "integer", Value: fmt.Sprint(value)}
	case float32, float64:
		return cell{Type: "real", Value: fmt.Sprint(value)}
	case []byte:
		return cell{Type: "blob", Value: "0x" + hex.EncodeToString(value)}
	case time.Time:
		return cell{Type: "text", Value: value.Format(time.RFC3339Nano)}
	default:
		return cell{Type: "text", Value: fmt.Sprint(value)}
	}
}
