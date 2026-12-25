import { defineConfig } from '@playwright/test'
export default defineConfig({ testDir: './tests', timeout: 30_000, use: { baseURL: 'http://127.0.0.1:5184', viewport: { width: 520, height: 900 } }, webServer: { command: 'npm run build && npm exec vite -- preview --host 127.0.0.1 --port 5184', url: 'http://127.0.0.1:5184' } })
