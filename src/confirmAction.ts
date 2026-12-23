// The Tauri dialog plugin overrides window.confirm with an asynchronous IPC call.
export function confirmAction(
  title: string,
  message: string,
  action: string,
  sections: { title: string; text: string; expanded?: boolean }[] = []
): Promise<boolean> {
  if (document.querySelector('dialog.confirm-action')) return Promise.resolve(false);
  const dialog = document.createElement('dialog');
  const trigger = document.activeElement;
  dialog.className = 'confirm-action';
  dialog.setAttribute('aria-labelledby', 'confirm-title');
  dialog.setAttribute('aria-describedby', 'confirm-message');
  const header = document.createElement('header');
  header.className = 'dialog-header';
  const heading = document.createElement('h2');
  heading.id = 'confirm-title';
  heading.textContent = title;
  header.append(heading);
  const body = document.createElement('p');
  body.id = 'confirm-message';
  body.textContent = message;
  const footer = document.createElement('footer');
  footer.className = 'dialog-footer';
  const cancel = document.createElement('button');
  cancel.textContent = '取消';
  cancel.autofocus = true;
  const approve = document.createElement('button');
  approve.className = 'danger bordered';
  approve.textContent = action;
  footer.append(cancel, approve);
  dialog.append(header, body, footer);
  if (sections.length) {
    const group = document.createElement('div');
    group.className = 'confirm-sections';
    for (const section of sections) {
      if (!section.text) continue;
      const details = document.createElement('details');
      const summary = document.createElement('summary');
      summary.textContent = section.title;
      const description = document.createElement('p');
      description.textContent = section.text;
      details.append(summary, description);
      details.open = !!section.expanded;
      group.append(details);
    }
    dialog.insertBefore(group, footer);
  }
  document.body.append(dialog);
  return new Promise((resolve) => {
    function finish(confirmed: boolean) {
      dialog.close();
      dialog.remove();
      if (trigger instanceof HTMLElement)
        requestAnimationFrame(() => {
          if (
            trigger.isConnected &&
            (document.activeElement === document.body || document.activeElement === trigger.closest('dialog'))
          )
            trigger.focus({ preventScroll: true });
        });
      resolve(confirmed);
    }
    cancel.onclick = () => finish(false);
    approve.onclick = () => finish(true);
    dialog.oncancel = (event) => {
      event.preventDefault();
      finish(false);
    };
    dialog.showModal();
  });
}
