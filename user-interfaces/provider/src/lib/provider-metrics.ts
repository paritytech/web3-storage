// SPDX-License-Identifier: GPL-3.0-only

/**
 * Storage totals from the provider node's Prometheus metrics.
 *
 * The node serves `/metrics` on its own port without CORS headers, so a
 * browser reaches it only through a proxy: `/provider-metrics` on the Vite dev
 * server, or a proxy the operator runs, set in `VITE_PROVIDER_METRICS_URL`.
 * An empty URL turns the metrics off.
 */
export const PROVIDER_METRICS_URL: string =
  import.meta.env.VITE_PROVIDER_METRICS_URL ?? (import.meta.env.DEV ? '/provider-metrics' : '')

/** The value of an unlabelled sample in a Prometheus text exposition. */
export function readGauge(text: string, name: string): bigint | undefined {
  for (const line of text.split('\n')) {
    const [metric, value] = line.split(' ')
    if (metric === name && value !== undefined) return BigInt(value)
  }
  return undefined
}

/** Node bytes the provider stores, or `undefined` if the metrics are unavailable. */
export async function fetchStoredBytes(metricsUrl: string): Promise<bigint | undefined> {
  try {
    const res = await fetch(metricsUrl)
    return res.ok ? readGauge(await res.text(), 'provider_storage_bytes') : undefined
  } catch {
    return undefined
  }
}
