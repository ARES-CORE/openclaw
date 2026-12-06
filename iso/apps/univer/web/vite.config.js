import { resolve } from 'node:path'
import { defineConfig } from 'vite'

export default defineConfig({
  base: './',
  build: {
    outDir: 'dist',
    chunkSizeWarningLimit: 8000,
    rollupOptions: {
      input: {
        index: resolve(import.meta.dirname, 'index.html'),
        sheets: resolve(import.meta.dirname, 'sheets.html'),
        docs: resolve(import.meta.dirname, 'docs.html'),
      },
    },
  },
})
