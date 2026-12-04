// SPDX-License-Identifier: GPL-3.0-only

import { afterEach, describe, expect, it, vi } from 'vitest'
import { fetchStoredBytes, readGauge } from './provider-metrics'

const SCRAPE = `# HELP provider_storage_bytes Node bytes charged against bucket quotas.
# TYPE provider_storage_bytes gauge
provider_storage_bytes 42949672960
# HELP provider_storage_bytes_extra A metric whose name starts with the same text.
provider_storage_bytes_extra 7
provider_process_start_time_seconds 1.7e9
provider_http_requests_total{method="GET",route="/health",status="200"} 3
`

describe('readGauge', () => {
  it('reads the sample with the exact name', () => {
    expect(readGauge(SCRAPE, 'provider_storage_bytes')).toBe(42949672960n)
    expect(readGauge(SCRAPE, 'provider_storage_bytes_extra')).toBe(7n)
  })

  it('accepts any whitespace between name and value', () => {
    expect(readGauge('provider_storage_bytes \t 42', 'provider_storage_bytes')).toBe(42n)
  })

  it('returns undefined for a missing metric', () => {
    expect(readGauge(SCRAPE, 'provider_storage_nodes')).toBeUndefined()
    expect(readGauge('', 'provider_storage_bytes')).toBeUndefined()
  })

  it('returns undefined for a missing or non-integer value', () => {
    expect(readGauge(SCRAPE, 'provider_process_start_time_seconds')).toBeUndefined()
    expect(readGauge('provider_storage_bytes NaN', 'provider_storage_bytes')).toBeUndefined()
    expect(readGauge('provider_storage_bytes ', 'provider_storage_bytes')).toBeUndefined()
  })
})

describe('fetchStoredBytes', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.useRealTimers()
  })

  it('reads provider_storage_bytes from the response', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(SCRAPE)))
    expect(await fetchStoredBytes('/provider-metrics')).toBe(42949672960n)
  })

  it('returns undefined for an error status', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(SCRAPE, { status: 502 })))
    expect(await fetchStoredBytes('/provider-metrics')).toBeUndefined()
  })

  it('returns undefined when the request fails', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => Promise.reject(new TypeError('Failed to fetch'))))
    expect(await fetchStoredBytes('/provider-metrics')).toBeUndefined()
  })

  it('gives up on a node that does not answer', async () => {
    vi.useFakeTimers()
    vi.stubGlobal(
      'fetch',
      vi.fn(
        (_url: string, init: RequestInit) =>
          new Promise((_resolve, reject) => {
            init.signal?.addEventListener('abort', () => reject(init.signal?.reason))
          }),
      ),
    )
    const stored = fetchStoredBytes('/provider-metrics')
    await vi.advanceTimersByTimeAsync(3000)
    expect(await stored).toBeUndefined()
  })
})
