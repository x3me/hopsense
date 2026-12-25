import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// The bundle is loaded from the app's own asset protocol, so every path is
// relative and nothing is fetched from a server: `base: './'` is what keeps
// it that way, and it is the one line that would break the no-network rule
// if it were a URL.
export default defineConfig({
  base: './',
  plugins: [react()],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    rollupOptions: {
      // Two entries: the window, and a preview page that renders a fixture
      // so the panel can be photographed on a machine with no screen.
      input: { index: 'index.html', preview: 'preview.html' },
    },
  },
  server: { port: 5183, strictPort: true },
})
