"""Oracle Thin 驱动进程。通过标准输入和输出交换逐行 JSON 消息。"""

import asyncio
import datetime
import decimal
import json
import ssl
import sys

import oracledb


def reply(kind, **fields):
    print(json.dumps({"kind": kind, **fields}, ensure_ascii=True, allow_nan=False), flush=True)


def cell(value):
    if value is None:
        return {"type": "null"}
    if isinstance(value, str):
        kind = "text"
    elif isinstance(value, bool):
        kind, value = "text", str(value).lower()
    elif isinstance(value, int):
        kind, value = "integer", str(value)
    elif isinstance(value, decimal.Decimal):
        kind, value = "decimal", str(value)
    elif isinstance(value, float):
        kind, value = "real", str(value)
    elif isinstance(value, bytes):
        kind, value = "blob", "0x" + value.hex()
    elif isinstance(value, (datetime.datetime, datetime.date)):
        kind, value = "text", value.isoformat(sep=" ") if isinstance(value, datetime.datetime) else value.isoformat()
    elif isinstance(value, datetime.timedelta):
        kind, value = "text", str(value)
    else:
        raise ValueError("结果中含有尚无法转换的 Oracle 数据类型")
    return {"type": kind, "value": value}


def bind(value):
    kind = value["type"]
    data = value.get("value")
    if kind == "null":
        return None
    if kind == "integer":
        return int(data)
    if kind == "decimal":
        return decimal.Decimal(data)
    if kind == "real":
        return float(data)
    if kind == "blob":
        return bytes.fromhex(data.removeprefix("0x"))
    return data


async def open_connection(request):
    options = dict(
        host=request["host"], port=request["port"], service_name=request["service"],
        user=request["user"], password=request["password"], tcp_connect_timeout=10,
        retry_count=0, disable_oob=True,
    )
    if request["tls"]:
        context = ssl.create_default_context(cafile=request["ca_file"])
        options.update(protocol="tcps", ssl_context=context, ssl_server_dn_match=True)
    connection = await oracledb.connect_async(**options)
    return connection


async def run(connection, request):
    try:
        with connection.cursor() as cursor:
            cursor.arraysize = 32
            cursor.prefetchrows = 32
            await cursor.execute(
                request["sql"], [bind(value) for value in request["params"]],
                fetch_decimals=True, fetch_lobs=False,
            )
            if cursor.description is None:
                reply("done", affected=max(cursor.rowcount, 0), truncated=False,
                      transaction=connection.transaction_in_progress)
                return
            reply("columns", names=[column.name for column in cursor.description])
            remaining = request["limit"]
            budget = request["bytes"]
            truncated = False
            while rows := await cursor.fetchmany(min(32, remaining + 1)):
                converted = []
                for row in rows:
                    if remaining == 0:
                        truncated = True
                        break
                    values = []
                    for value in row:
                        if isinstance(value, oracledb.AsyncLOB):
                            # LOB 长度对二进制值按字节计算，对字符值按字符计算。
                            value = await value.read(1, budget + 1) if budget else b""
                        values.append(cell(value))
                    size = sum(len(value.get("value", "").encode("utf-8")) + 16 for value in values)
                    if size > budget:
                        truncated = True
                        break
                    converted.append(values)
                    remaining -= 1
                    budget -= size
                if converted:
                    reply("rows", values=converted)
                if truncated:
                    break
                await asyncio.sleep(0)
            reply("done", affected=None, truncated=truncated,
                  transaction=connection.transaction_in_progress)
    except oracledb.Error as error:
        # 驱动消息可能带连接描述符。跨进程仅返回错误编号。
        details = error.args[0]
        reply("error", code=details.full_code, transaction=connection.transaction_in_progress,
              lost=not connection.is_healthy())
    except (ValueError, OverflowError, decimal.InvalidOperation):
        reply("error", code="VALUE", transaction=connection.transaction_in_progress, lost=False)


async def main():
    first = await asyncio.to_thread(sys.stdin.buffer.readline)
    if not first:
        return
    try:
        connection = await open_connection(json.loads(first))
    except oracledb.Error as error:
        reply("error", code=error.args[0].full_code, transaction=False, lost=False)
        return
    except (OSError, ValueError):
        reply("error", code="CONNECT", transaction=False, lost=False)
        return
    reply("ready")
    active = None
    try:
        while line := await asyncio.to_thread(sys.stdin.buffer.readline):
            request = json.loads(line)
            if request["op"] == "cancel":
                if active is not None and not active.done():
                    connection.cancel()
                continue
            if active is not None and not active.done():
                raise RuntimeError("同一 Oracle 会话已有操作正在运行")
            if active is not None:
                active.result()
            active = asyncio.create_task(run(connection, request))
    finally:
        if active is not None and not active.done():
            connection.cancel()
            await active
        await connection.close()


if __name__ == "__main__":
    asyncio.run(main())
