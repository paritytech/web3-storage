// SPDX-License-Identifier: GPL-3.0-only

/**
 * The node serves `/metrics` without CORS headers, so the dashboard reads it
 * through this Vite dev server proxy. The proxy targets the local node, so the
 * dashboard uses it only in dev with the `local` network selected.
 */
export const LOCAL_METRICS_URL = '/provider-metrics'

/** The dashboard polls the chain together with the metrics; a slow node must not hold back the chain data. */
const FETCH_TIMEOUT_MS = 3000

/**
 * The integer value of an unlabelled sample in a Prometheus text exposition,
 * or `undefined` if the sample is missing or not an integer.
 */
export function readGauge(text: string, name: string): bigint | undefined {
  for (const line of text.split('\n')) {
    const [metric, value] = line.trim().split(/\s+/)
    if (metric === name) return /^\d+$/.test(value ?? '') ? BigInt(value) : undefined
  }
  return undefined
}

/** Node bytes the provider stores, or `undefined` if the metrics are unavailable. */
export async function fetchStoredBytes(metricsUrl: string): Promise<bigint | undefined> {
  try {
    const res = await fetch(metricsUrl, { signal: AbortSignal.timeout(FETCH_TIMEOUT_MS) })
    return res.ok ? readGauge(await res.text(), 'provider_storage_bytes') : undefined
  } catch {
    return undefined
  }
}
