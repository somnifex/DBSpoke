// 部分 WebView 会在选词按键送达前结束组字，此时仍以 229 标记输入法处理的按键。
export function isImeKey(event: KeyboardEvent) {
  return event.isComposing || event.keyCode === 229;
}
