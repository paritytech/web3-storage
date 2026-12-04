// SPDX-License-Identifier: GPL-3.0-only

import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'
import path from 'path'

const base = process.env.GITHUB_PAGES ? '/web3-storage/provider/' : '/'

export default defineConfig({
  base,
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      '@': path.resolve(__dirname, './src'),
    },
  },
  server: {
    port: 5175,
    proxy: {
      // The local node's metrics port, which serves no CORS headers. Used when
      // VITE_PROVIDER_METRICS_URL=/provider-metrics.
      '/provider-metrics': {
        target: `http://127.0.0.1:${process.env.PROMETHEUS_PORT ?? '9620'}`,
        rewrite: () => '/metrics',
      },
    },
  },
})
