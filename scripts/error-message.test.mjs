import assert from 'node:assert/strict';
import test from 'node:test';
import { connectionHint, errorMessage } from '../src/errorMessage.ts';

test('连接失败给出对应检查项，未知结果不建议重放', () => {
  assert.match(connectionHint('certificate error'),/CA/);
  assert.match(connectionHint('authentication failed'),/凭据/);
  assert.match(connectionHint('连接超时'),/端口/);
  assert.equal(connectionHint('提交结果未知'),'');
});

test('读取错误保留业务消息并去掉 Error 前缀', () => {
  assert.equal(errorMessage(new Error('字段暂不可用')), '字段暂不可用');
  assert.equal(errorMessage('连接已断开'), '连接已断开');
});
