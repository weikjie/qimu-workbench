import { resolve } from 'node:path'
import { defineConfig, externalizeDepsPlugin } from 'electron-vite'
import react from '@vitejs/plugin-react'
import packageManifest from './package.json'

export default defineConfig({
  main: {
    plugins: [externalizeDepsPlugin()],
    resolve: {
      alias: {
        '@shared': resolve('src/shared')
      }
    }
  },
  preload: {
    plugins: [externalizeDepsPlugin()],
    resolve: {
      alias: {
        '@shared': resolve('src/shared')
      }
    }
  },
  renderer: {
    define: {
      __APP_VERSION__: JSON.stringify(packageManifest.version)
    },
    resolve: {
      alias: {
        '@renderer': resolve('src/renderer/src'),
        '@shared': resolve('src/shared')
      }
    },
    build: {
      // electron-vite leaves renderer output unminified by default. Shipping
      // minified chunks cuts the work a low-end machine does on every window
      // boot (the capture overlay is its own window and benefits most).
      minify: 'oxc',
      rollupOptions: {
        // Capture overlays and pinned images boot from their own tiny shells
        // instead of loading the workbench application bundle.
        input: {
          index: resolve('src/renderer/index.html'),
          shot: resolve('src/renderer/shot.html'),
          pin: resolve('src/renderer/pin.html')
        }
      }
    },
    plugins: [react()]
  }
})
