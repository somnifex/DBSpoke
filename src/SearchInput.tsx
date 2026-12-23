import { useRef, useState, type ComponentProps } from 'react';
import { isImeKey } from './ime';

type SearchProps = Omit<ComponentProps<'input'>, 'type' | 'value' | 'onChange' | 'onCompositionStart' | 'onCompositionEnd'> & {
  value: string;
  onValueChange: (text: string) => void;
};

// 组字只更新输入框。确认时读取整段文字，保留前后缀和选区替换结果。
export function SearchInput({ value, onValueChange, onKeyDown, onBlur, ...props }: SearchProps) {
  const composing = useRef(false);
  const [draft, setDraft] = useState<string>();
  return <input {...props} type="search" value={draft ?? value}
    onCompositionStart={() => { composing.current = true; }}
    onChange={event => {
      const text = event.currentTarget.value;
      if (composing.current) setDraft(text);
      else if (text !== value) onValueChange(text);
    }}
    onCompositionEnd={event => {
      if (!composing.current) return;
      composing.current = false;
      setDraft(undefined);
      if (event.currentTarget.value !== value) onValueChange(event.currentTarget.value);
    }}
    onBlur={event => {
      // 输入法被切走且没有送达结束事件时，丢弃未确认的拼音。
      composing.current = false;
      setDraft(undefined);
      onBlur?.(event);
    }}
    onKeyDown={event => {
      if (!composing.current && !isImeKey(event.nativeEvent)) onKeyDown?.(event);
    }}
  />;
}
