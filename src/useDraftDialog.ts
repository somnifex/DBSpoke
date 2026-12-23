import { useId, useLayoutEffect, useRef } from 'react';

// 工作台切换时只关闭原生弹窗，保留草稿与等待中的写入状态。
export function useDraftDialog(active: boolean) {
  const dialog = useRef<HTMLDialogElement>(null);
  const headingId = useId();
  useLayoutEffect(() => {
    const element = dialog.current;
    if (!active || !element) return;
    element.showModal();
    return () => element.close();
  }, [active]);
  return { dialog, headingId };
}
