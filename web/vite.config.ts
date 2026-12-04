import { defineConfig } from 'vite';
import { fileURLToPath, URL } from 'node:url';

// The Ultron server serves the built assets from `/app/web/dist` and proxies
// the API under the same origin, so the client must never hard-code a host.
// `VITE_API_BASE` exists only for the dev server proxy target.
const apiBase = process.env.VITE_API_BASE ?? '';

export default defineConfig({
  base: './',
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    sourcemap: false,
    // The server mounts the bundle at /app/web/dist and serves it as static
    // files, so every asset reference has to stay relative.
    assetsDir: 'assets',
  },
  server: {
    port: 5173,
    strictPort: false,
    proxy: {
      '/api': {
        target: apiBase || 'http://127.0.0.1:8787',
        changeOrigin: true,
        ws: true,
      },
    },
  },
  preview: {
    port: 4173,
  },
});
