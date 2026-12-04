// SPDX-License-Identifier: GPL-3.0-only

/**
 * Storage totals from the provider node's Prometheus metrics.
 *
 * `VITE_PROVIDER_METRICS_URL` sets the metrics URL; unset or empty turns the
 * metrics off. It must point at the node of the selected provider. The node
 * serves `/metrics` without CORS headers, so the URL is a proxy: in dev,
 * `/provider-metrics` on the Vite server, which forwards to the local node's
 * `PROMETHEUS_PORT` (default 9620).
 */
export const PROVIDER_METRICS_URL: string = import.meta.env.VITE_PROVIDER_METRICS_URL ?? ''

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
