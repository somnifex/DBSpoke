import { useContext, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { identifierQuote } from './objectPreview';
import { isImeKey } from './ime';
import { PreferencesContext } from './preferences';
import { basicSetup } from 'codemirror';
import { startCompletion } from '@codemirror/autocomplete';
import { schemaCompletionSource, sql, MSSQL, MySQL, PLSQL, PostgreSQL, SQLite, SQLDialect, StandardSQL, type SQLNamespace } from '@codemirror/lang-sql';
import { ensureSyntaxTree, syntaxHighlighting, syntaxTree } from '@codemirror/language';
import { tagHighlighter, tags } from '@lezer/highlight';
import { Compartment, EditorState, Prec, StateEffect } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { api, usesMysql, usesOracle, type Driver, type FileDriver, type Profile, type SqlCatalog } from './api';

const editorPhrases = EditorState.phrases.of({
  Find: '查找', Replace: '替换', next: '下一个', previous: '上一个', all: '全选',
  'match case': '区分大小写', regexp: '正则表达式', 'by word': '全词匹配',
  replace: '替换', 'replace all': '全部替换', close: '关闭', 'Go to line': '跳转到行', go: '跳转',
  'current match': '当前匹配', 'on line': '所在行', 'replaced match on line $': '已替换第 $ 行的匹配项',
  'replaced $ matches': '已替换 $ 处', 'Fold line': '折叠行', 'Unfold line': '展开行',
  'Completions': '补全建议', 'No completions': '无补全建议',
});

// 只为主题实际着色的词类生成节点，减少逐键输入时 WebKit 的原生撤销登记。
const editorHighlighter = tagHighlighter([
  { tag: tags.keyword, class: 'tok-keyword' },
  { tag: tags.typeName, class: 'tok-typeName' },
  { tag: tags.string, class: 'tok-string' },
  { tag: [tags.regexp, tags.escape, tags.special(tags.string)], class: 'tok-string2' },
  { tag: tags.number, class: 'tok-number' },
  { tag: tags.atom, class: 'tok-atom' },
  { tag: tags.bool, class: 'tok-bool' },
  { tag: tags.comment, class: 'tok-comment' },
  { tag: tags.invalid, class: 'tok-invalid' },
]);

// SQLite 也支持方括号标识符，沿用原方言的其余配置。
const sqliteDialect = SQLDialect.define({ ...SQLite.spec, identifierQuotes: '`"[' });
const dialectFor = (driver: Driver | FileDriver) => {
  if (driver === 'sqlite') return sqliteDialect;
  if (usesOracle(driver) || driver === 'dameng') return PLSQL;
  if (driver === 'sqlserver' || driver === 'iris' || driver === 'cache') return MSSQL;
  if (driver === 'hive' || driver === 'tdengine') return MySQL;
  if (driver === 'firebird' || driver === 'presto' || driver === 'trino' || driver === 'gbase8s') return StandardSQL;
  return usesMysql(driver) ? MySQL : PostgreSQL;
};

export interface EditorSession { state?: EditorState; scroll?: ReturnType<EditorView['scrollSnapshot']> }

// 标签保存的 EditorState 会保留监听器。让视图和清理函数独享作用域，避免监听器连带保留已销毁的视图。
function mountEditor(parent: HTMLElement, state: EditorState, session: EditorSession, editor: React.RefObject<EditorView | null>) {
  const view = new EditorView({ parent, state, scrollTo: session.scroll });
  session.state = undefined;
  session.scroll = undefined;
  editor.current = view;
  return () => {
    // 按文档位置保存滚动锚点，避免长文档重新测量行高后跳到其他行。
    session.scroll = view.scrollSnapshot();
    // 先从视图卸下语言与补全，避免浏览器暂留的编辑节点继续引用旧目录。
    view.dispatch({ effects: StateEffect.reconfigure.of(basicSetup) });
    session.state = view.state;
    view.destroy();
    editor.current = null;
  };
}

// 工作台每个窗口只有一个活动编辑器。允许一次慢读取期间立即加载新标签，
// 两次 SQLite 读取都未完成时，仅保留当前视图的待发请求。
let sqliteReads = 0;
let waitingCatalog: (() => void) | undefined;
function scheduleSqliteCatalog(read: () => Promise<void>) {
  const start = () => {
    sqliteReads++;
    void read().finally(() => {
      sqliteReads--;
      const next = waitingCatalog;
      waitingCatalog = undefined;
      next?.();
    });
  };
  if (sqliteReads < 2) start();
  else waitingCatalog = start;
  return () => { if (waitingCatalog === start) waitingCatalog = undefined; };
}

export function Editor({ initial, dark, profile, catalogEnabled, schema, catalogRevision, onEdit, onSelection, onRunCurrent, editor, session }: {
  session: EditorSession;
  initial: string;
  dark: boolean;
  profile: Profile;
  catalogEnabled: boolean;
  schema: string | null;
  catalogRevision: number;
  onEdit: (value: string) => void;
  onSelection: (selected:boolean) => void;
  onRunCurrent: () => void;
  editor: React.RefObject<EditorView | null>;
}) {
  const host = useRef<HTMLDivElement>(null);
  const initialDoc = useRef(initial);
  const callbacks = useRef({ onEdit, onRunCurrent, onSelection });
  const [catalogExtension] = useState(() => new Compartment());
  const [themeExtension] = useState(() => new Compartment());
  const { tabSize, wrapLines } = useContext(PreferencesContext);
  const driver = profile.network?.driver ?? profile.fileDriver ?? 'sqlite';
  const flux = profile.network?.influx?.version === '2';
  useLayoutEffect(() => { callbacks.current = { onEdit, onRunCurrent, onSelection }; }, [onEdit, onRunCurrent, onSelection]);
  useLayoutEffect(() => {
    const extensions = [
          basicSetup,
          editorPhrases,
          themeExtension.of([]),
          syntaxHighlighting(editorHighlighter),
          ...(flux ? [] : [sql({ dialect: dialectFor(driver) })]),
          catalogExtension.of([]),
          EditorView.contentAttributes.of({ 'aria-label': flux ? 'Flux 编辑器' : 'SQL 编辑器' }),
          Prec.highest(keymap.of([{ key: 'Mod-Enter', run: () => {
            callbacks.current.onRunCurrent();
            return true;
          } }])),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) callbacks.current.onEdit(update.state.doc.toString());
            if (update.startState.selection.main.empty !== update.state.selection.main.empty) callbacks.current.onSelection(!update.state.selection.main.empty);
          }),
    ];
    // 重新绑定当前视图的回调与补全，保留标签原有的历史和选区。
    const state = session.state?.update({ effects: StateEffect.reconfigure.of(extensions) }).state
      ?? EditorState.create({ doc: initialDoc.current, extensions });
    return mountEditor(host.current!, state, session, editor);
  }, [catalogExtension, driver, editor, flux, themeExtension, session]);
  useEffect(() => {
    editor.current?.dispatch({ effects: themeExtension.reconfigure([EditorView.darkTheme.of(dark), EditorState.tabSize.of(tabSize), wrapLines ? EditorView.lineWrapping : []]) });
  }, [dark, driver, editor, flux, themeExtension, tabSize, wrapLines, session]);
  useEffect(() => {
    let view = editor.current;
    if (!view) return;
    view.dispatch({ effects: catalogExtension.reconfigure([]) });
    const {id, sqlRevision} = profile;
    if (!catalogEnabled || !sqlRevision || flux || (driver === 'mysql' && !profile.network?.database && !schema)) return;
    const read = async () => {
      try {
        const catalog = await api.sqlCatalog(id, sqlRevision, schema);
        if (view && editor.current === view) {
          view.dispatch({ effects: catalogExtension.reconfigure(catalogCompletion(driver, catalog, schema)) });
        }
      } catch {
        // 目录不可用时仍可编辑，下一次刷新重新读取。
      }
    };
    const cancelWaiting = driver === 'sqlite' ? scheduleSqliteCatalog(read) : undefined;
    if (!cancelWaiting) void read();
    return () => {
      view = null;
      cancelWaiting?.();
    };
  }, [catalogEnabled, catalogExtension, catalogRevision, driver, editor, flux, profile, schema]);
  return <div className="editor" ref={host} onKeyDownCapture={e => {
    // 首个字符落入文档前，CodeMirror 已开始组字。先让输入法处理确认键和组合键。
    const mod = e.ctrlKey || e.metaKey;
    if ((e.key === 'Enter' || mod) && (isImeKey(e.nativeEvent) || editor.current?.compositionStarted)) {
      e.stopPropagation();
      return;
    }
    if (e.key === 'Enter' && mod && e.repeat) {
      e.preventDefault();
      e.stopPropagation();
    }
  }}/>;
}

function catalogCompletion(driver: Driver | FileDriver, catalog: SqlCatalog, schemaOverride: string | null) {
  const dialect = dialectFor(driver);
  const quote = identifierQuote(driver);
  const doubleQuote = (name: string) => name.replaceAll(quote, quote + quote);
  const namespaceKey = (name: string) => doubleQuote(name).replaceAll('.', '\\.');
  const completion = (name: string, type: string) => ({ label: name, type, identifier: name, apply: quote + doubleQuote(name) + quote });
  const schema: Record<string, SQLNamespace> = Object.create(null);
  // 同一份目录内复用同名字段的补全项，目录更新后自然释放。
  const columnCompletions = new Map<string, ReturnType<typeof completion>>();
  const columnCompletion = (name: string) => {
    let option = columnCompletions.get(name);
    if (!option) columnCompletions.set(name, option = completion(name, 'property'));
    return option;
  };
  // CodeMirror 解析表名、Schema 和别名。每张表只登记一个入口，命中后才展开字段。
  type Fields = { groups: string[][]; options?: ReturnType<typeof completion>[] };
  const schemas = new Map<string, Map<string, Fields>>();
  for (const [name, table, columns] of catalog.tables) {
    let tables = schemas.get(name);
    if (!tables) schemas.set(name, tables = new Map());
    const fields = tables.get(table);
    if (fields) fields.groups.push(columns);
    else tables.set(table, { groups: [columns] });
  }
  for (const [name, tables] of schemas) {
    const children: Record<string, SQLNamespace> = Object.create(null);
    for (const [table, fields] of tables) {
      const entry = { label: '', fields };
      children[namespaceKey(table)] = { self: completion(table, 'class'), children: [entry] };
    }
    schema[namespaceKey(name)] = { self: completion(name, 'namespace'), children };
  }
  const defaultSchema = schemaOverride ?? catalog.defaultSchema;
  const source = schemaCompletionSource({ dialect, schema, defaultSchema: defaultSchema ? doubleQuote(defaultSchema) : undefined });
  const autocomplete: typeof source = async (context) => {
    const node = syntaxTree(context.state).resolveInner(context.pos, -1);
    if (['String', 'LineComment', 'BlockComment'].includes(node.name)) return null;
    const result = await source(context);
    if (!result) return null;
    const first = result.options[0];
    const fields = first && 'fields' in first ? first.fields as Fields : undefined;
    if (fields && !fields.options) {
      const names = new Set<string>();
      for (const group of fields.groups) for (const column of group) names.add(column);
      fields.options = Array.from(names, columnCompletion);
      fields.groups = [];
    }
    if (node.name !== 'QuotedIdentifier') return fields?.options ? { ...result, options: fields.options } : result;
    const opening = context.state.sliceDoc(result.from, result.from + 1);
    const closing = opening === '[' ? ']' : opening;
    return {
      ...result,
      options: (fields?.options ?? result.options).map((option) => {
        if (!('identifier' in option) || typeof option.identifier !== 'string') return option;
        // 表名候选已由 CodeMirror 加引号，延迟生成的字段需要相同的显示格式。
        const label = fields && !option.label.startsWith(opening) ? opening + option.label + closing : option.label;
        // SQLite 不支持用 ]] 转义名称里的 ]，此时改用双引号。
        if (driver === 'sqlite' && opening === '[' && option.identifier.includes(']')) {
          return { ...option, label, apply: quote + doubleQuote(option.identifier) + quote };
        }
        return { ...option, label, apply: opening + option.identifier.replaceAll(closing, closing + closing) + closing };
      }),
    };
  };
  return dialect.language.data.of({ autocomplete });
}

export function showCompletion(view: EditorView | null) {
  if (!view || view.compositionStarted) return;
  view.focus();
  startCompletion(view);
}

export function currentStatement(view: EditorView, driver: Driver | FileDriver): { sql: string; cursor?: number } {
  const { from, to } = view.state.selection.main;
  if (from !== to) return { sql: view.state.sliceDoc(from, to) };
  if (driver === 'influxdb' || driver === 'iotdb') return { sql: view.state.doc.toString() };
  if (usesOracle(driver) || ['dameng', 'hive', 'iris', 'cache', 'gbase8s', 'sqlite', 'firebird', 'trino', 'presto', 'clickhouse', 'tdengine'].includes(driver)) {
    return { sql: view.state.doc.toString(), cursor: from };
  }
  if (usesMysql(driver)) {
    const sql = view.state.doc.toString();
    if (/^[\t\v\f\r ]*DELIMITER(?:\s|$)/im.test(sql)) return { sql, cursor: from };
  }
  const tree = ensureSyntaxTree(view.state, view.state.doc.length);
  if (!tree) throw new Error('当前语句仍在解析中。请重试，或选中要执行的 SQL 后运行。');
  const statements = tree.topNode.getChildren('Statement');
  const statement = statements.find((node) => from < node.to) ?? statements.at(-1);
  return { sql: statement ? view.state.sliceDoc(statement.from, statement.to) : view.state.doc.toString() };
}
