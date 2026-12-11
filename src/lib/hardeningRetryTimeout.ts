/**
 * R9 / Discord #3: Bounded client-side timeout for the Security hardening Retry
 * button so a hung UAC / PowerShell prompt in a VM or behind another window
 * never traps the button in a permanent "Retrying…" spinner.
 */
export const HARDENING_RETRY_TIMEOUT_MS = 60_000

const TIMEOUT_MESSAGE =
  'Administrator prompt timed out or did not appear — check if a UAC prompt is behind another window, click Retry again, or run the manual command below in an Administrator PowerShell.'

export function invokeHardeningRetryWithTimeout<T>(
  run: () => Promise<T>,
  timeoutMs: number = HARDENING_RETRY_TIMEOUT_MS,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    let settled = false
    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      reject(new Error(TIMEOUT_MESSAGE))
    }, timeoutMs)

    Promise.resolve()
      .then(run)
      .then(
        (value) => {
          if (settled) return
          settled = true
          clearTimeout(timer)
          resolve(value)
        },
        (err) => {
          if (settled) return
          settled = true
          clearTimeout(timer)
          reject(err)
        },
      )
  })
}

/**
 * R9 (H3): Boot-mounted warnings pulled via `get_hardening_status` carry no
 * `manualCommand` string. When Retry times out or fails (e.g. another UAC
 * prompt is in flight), fetch the read-only `get_manual_hardening_command` so
 * the user always receives a copyable Administrator PowerShell fallback.
 */
export async function resolveManualHardeningCommand(
  existing: string | undefined,
  fetchCommand: () => Promise<string>,
): Promise<string | null> {
  if (existing && existing.trim().length > 0) {
    return existing
  }
  try {
    const fetched = await fetchCommand()
    return fetched && fetched.trim().length > 0 ? fetched : null
  } catch {
    return null
  }
}
