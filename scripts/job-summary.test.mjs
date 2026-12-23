import assert from 'node:assert/strict';
import test from 'node:test';
import { jobLogPending, jobSummary } from '../src/jobSummary.ts';

test('复查只跟踪尚未完成调度或等待执行回执的记录', () => {
  const pending = (triggerCode, handleCode) => jobLogPending(JSON.stringify({ triggerCode, handleCode }));
  assert.equal(pending(0, 0), true);
  assert.equal(pending('200', '0'), true);
  assert.equal(pending(500, 0), false);
  for (const code of [200, 500, 502, 207, null]) assert.equal(pending(200, code), false);
  assert.equal(jobLogPending('invalid'), false);
});

test('任务摘要兼容旧、新版名称和调度开关', () => {
  const task = { id: 8, jobGroup: 3, jobDesc: '报表', triggerStatus: 0 };
  assert.equal(jobSummary(JSON.stringify(task), '任务'), '任务 8 · 执行器组 3 · 调度已暂停 · 报表');
  const next = { ...task, name: '日报', triggerStatus: 1 };
  assert.equal(jobSummary(JSON.stringify(next), '任务'), '任务 8 · 执行器组 3 · 调度已启用 · 日报');
});

test('调度受理、调度失败、执行终态分别展示', () => {
  const log = (triggerCode, handleCode) => jobSummary(JSON.stringify({
    id: 15, jobId: 8, jobGroup: 3, triggerCode, handleCode, triggerTime: '2026-12-13 10:12:50',
  }), '执行日志');
  assert.equal(log(200, 0), '日志 15 · 任务 8 · 执行器组 3 · 调度成功 · 执行待回执 · 2026-12-13 10:12:50');
  assert.match(log(0, 0), /调度待确认 · 执行无回执/);
  assert.match(log(500, 0), /调度失败 · 执行无回执/);
  assert.match(log(200, 502), /执行超时/);
  assert.match(log(200, 500), /执行失败/);
  assert.match(log('200', '200'), /执行成功/);
  assert.match(log(null, 207), /调度未知 · 执行未知（207）/);
});

test('缺失状态保持未知，异常内容可查看原文', () => {
  assert.match(jobSummary('{}', '任务'), /调度未知/);
  assert.match(jobSummary('{}', '执行日志'), /调度未知 · 执行未知/);
  for (const text of ['null', 'invalid', '[]']) assert.equal(jobSummary(text, '任务'), text);
});
