import { defineConfig } from 'vitest/config'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'

// Tauri expects a fixed port and no auto-open.
export default defineConfig({
  plugins: [vue(), tailwindcss()],
  clearScreen: false,
  server: { port: 1420, strictPort: true, host: '0.0.0.0', watch: { ignored: ['**/src-tauri/**', '**/crates/**'] } },
  envPrefix: ['VITE_', 'TAURI_ENV_'],
  build: {
    target: 'es2021',
    sourcemap: false,
  },
  test: { environment: 'happy-dom', include: ['src/**/*.test.ts'] },
})
