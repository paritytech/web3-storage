// SPDX-License-Identifier: GPL-3.0-only

/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** URL of the selected provider node's metrics; unset or empty turns them off. */
  readonly VITE_PROVIDER_METRICS_URL?: string
}
