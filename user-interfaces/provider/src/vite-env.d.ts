// SPDX-License-Identifier: GPL-3.0-only

/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** URL of the provider node's metrics; empty turns them off. */
  readonly VITE_PROVIDER_METRICS_URL?: string
}
