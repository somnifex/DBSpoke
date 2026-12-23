import type { SearchTask } from './api';

export type WriteTarget = { name: string; index: string; revision: string; endpoint: string };
export type WriteTask = WriteTarget & { uid: string; submitted: Date; result?: SearchTask; error?: string };
type TaskKey = Pick<WriteTask, 'revision' | 'index' | 'uid'>;

export function acceptTask(tasks: WriteTask[], task: WriteTask) {
  return [task, ...tasks.filter((item) => item.revision !== task.revision)];
}

export function updateTask(tasks: WriteTask[], key: TaskKey, change: Pick<WriteTask, 'result' | 'error'>) {
  return tasks.map((task) => task.revision === key.revision && task.index === key.index && task.uid === key.uid
    ? { ...task, ...change } : task);
}

export function isPolling(task?: WriteTask) {
  return !!task && task.error === undefined && (!task.result || ['enqueued', 'processing'].includes(task.result.status));
}
