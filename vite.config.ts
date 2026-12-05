import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

const pkg = JSON.parse(
  readFileSync(new URL('./package.json', import.meta.url), 'utf8')
) as { version: string }

const entry = (file: string): string => fileURLToPath(new URL(file, import.meta.url))

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      '@shared': entry('./src/shared')
    }
  },
  // The version badge in the sidebar reads this global; the Electron build
  // injected it the same way, so keep the same contract for the shared code.
  define: {
    __APP_VERSION__: JSON.stringify(pkg.version)
  },
  // Tauri's dev server must not clear the Rust log output.
  clearScreen: false,
  // TAURI_ prefixed variables are read by Tauri tooling inside the renderer.
  envPrefix: ['VITE_', 'TAURI_'],
  server: {
    // Bind the same loopback address that `build.devUrl` points at.
    host: '127.0.0.1',
    port: 1420,
    strictPort: true
  },
  build: {
    minify: 'oxc',
    rollupOptions: {
      // The workbench shell, the capture overlay and the pinned-image window
      // are three separate documents with three separate entry points.
      input: {
        index: entry('./index.html'),
        shot: entry('./shot.html'),
        pin: entry('./pin.html'),
        print: entry('./print.html')
      }
    }
  }
})
