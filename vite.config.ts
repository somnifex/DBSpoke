import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  build: { license: { fileName: 'third-party-frontend.md' } },
  server: { watch: { ignored: ['**/target/**'] } },
});
