import { useState } from 'react';
import type { ReadRequest } from './api';

export function CancelReadButton({ request, label }: { request: ReadRequest; label: string }) {
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState('');
  return <>
    <button type="button" disabled={stopping} onClick={() => {
      setStopping(true);
      setError('');
      void request.stop().catch((error) => {
        setStopping(false);
        setError(String(error));
      });
    }}>{stopping ? '正在取消…' : label}</button>
    {error && <span role="alert" className="error">取消失败。{error}</span>}
  </>;
}
