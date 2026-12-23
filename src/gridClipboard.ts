export function quoteClipboardField(value: string) {
  return value === '' || /["\t\r\n]/.test(value) ? '"' + value.replaceAll('"', '""') + '"' : value;
}

export function parseClipboardRows(text: string): string[][] {
  const quotedField = /"((?:[^"]|"")*)"(?=[\t\r\n]|$)/y;
  const plainField = /[^\t\r\n]*/y;
  const newline = /\r\n|[\r\n]/y;
  const rows: string[][] = [];
  let row: string[] = [];
  let position = 0;

  while (true) {
    quotedField.lastIndex = position;
    plainField.lastIndex = position;
    const quoted = text[position] === '"' ? quotedField.exec(text) : null;
    const field = quoted ?? plainField.exec(text)!;
    row.push(quoted ? quoted[1].replaceAll('""', '"') : field[0]);
    position += field[0].length;

    if (text[position] === '\t') {
      position++;
      continue;
    }

    rows.push(row);
    newline.lastIndex = position;
    if (!newline.exec(text) || newline.lastIndex === text.length) return rows;
    position = newline.lastIndex;
    row = [];
  }
}
