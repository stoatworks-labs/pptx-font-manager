import type { FontInventory } from './fontcheck'
import { adobeSyncedFamilies } from './adobe-sync'

/**
 * Asking the desktop app what is installed, from a page that cannot see for
 * itself.
 *
 * This exists for the PowerPoint add-in. Its task pane on macOS is a
 * WKWebView, and a WKWebView only resolves the fonts macOS ships with:
 * measured on macOS 26.4, Arial and Gill Sans answer the canvas probe while
 * Aptos and Segoe UI, sitting in /Library/Fonts, do not. So every font the
 * user or Office installed reads as missing, and nothing in the page can fix
 * that. The desktop app can — it reads the OS font registry — so when it is
 * running, the pane asks it.
 *
 * **The reply is an image, and that is not a joke.** The pane is https and the
 * app listens on plain http. WebKit blocks `fetch`, XHR and WebSocket from one
 * to the other as mixed content, loopback included; it still loads an `<img>`.
 * So the app answers with a PNG whose pixels are the JSON, served with a CORS
 * header naming this origin, and the bytes are read back off a canvas. The
 * other half is `src-tauri/src/helper.rs`; the two must agree on everything
 * below.
 *
 * No Tauri import, deliberately: the add-in bundles this file and must not
 * drag the desktop bridge in with it.
 */

/** Fixed on both sides — there is nobody to tell the pane where to look. */
export const HELPER_PORT = 47538

const ENDPOINT = `http://127.0.0.1:${HELPER_PORT}/v1/inventory.png`

/** The newest reply shape this code reads. */
const PROTOCOL = 1

/**
 * Longest query string sent in one request. Well under the app's 64 KB header
 * limit; a deck with more font names than fit is asked about in batches.
 */
const MAX_QUERY = 6000

export interface HelperReply {
  protocol: number
  families: string[]
  faces: string[]
  familyFiles?: Array<{ family: string; path: string }>
  error?: string
}

/**
 * Recover the reply from a canvas's RGBA bytes.
 *
 * Three payload bytes a pixel — alpha is skipped, because a canvas stores
 * premultiplied colour and would not hand it back intact. The first four bytes
 * are the payload's length, big-endian; the rest of the last row is padding.
 * Throws on anything that is not a well-formed reply.
 */
export function decodeHelperPixels(rgba: ArrayLike<number>): HelperReply {
  const bytes = new Uint8Array(Math.floor(rgba.length / 4) * 3)
  for (let i = 0, j = 0; i + 3 < rgba.length; i += 4) {
    bytes[j++] = rgba[i]!
    bytes[j++] = rgba[i + 1]!
    bytes[j++] = rgba[i + 2]!
  }
  if (bytes.length < 4) throw new Error('Helper reply is too small to hold a length.')
  const length = ((bytes[0]! << 24) | (bytes[1]! << 16) | (bytes[2]! << 8) | bytes[3]!) >>> 0
  if (length > bytes.length - 4) throw new Error('Helper reply is shorter than it says it is.')
  const reply = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(4, 4 + length))) as HelperReply
  if (typeof reply !== 'object' || reply === null) throw new Error('Helper reply is not an object.')
  if (reply.error) throw new Error(reply.error)
  if (!(reply.protocol <= PROTOCOL)) throw new Error('The desktop app is newer than this page understands.')
  if (!Array.isArray(reply.families) || !Array.isArray(reply.faces)) throw new Error('Helper reply has no font list.')
  return reply
}

/** Split names into query strings no longer than `MAX_QUERY`. Always at least one. */
export function helperQueries(wanted: string[]): string[] {
  const queries: string[] = []
  let current = ''
  for (const name of new Set(wanted.map((w) => w.trim()).filter(Boolean))) {
    const part = `wanted=${encodeURIComponent(name)}`
    if (current && current.length + 1 + part.length > MAX_QUERY) {
      queries.push(current)
      current = ''
    }
    current = current ? `${current}&${part}` : part
  }
  queries.push(current)
  return queries
}

function loadReply(url: string, timeoutMs: number): Promise<HelperReply> {
  return new Promise((resolve, reject) => {
    const img = new Image()
    const timer = setTimeout(() => {
      img.src = ''
      reject(new Error('The desktop app did not answer in time.'))
    }, timeoutMs)
    // Without this the image still loads, and the canvas it is drawn to
    // becomes unreadable.
    img.crossOrigin = 'anonymous'
    img.onload = () => {
      clearTimeout(timer)
      try {
        const canvas = document.createElement('canvas')
        canvas.width = img.naturalWidth
        canvas.height = img.naturalHeight
        const c = canvas.getContext('2d', { willReadFrequently: true })
        if (!c) throw new Error('Canvas 2D context unavailable.')
        c.drawImage(img, 0, 0)
        resolve(decodeHelperPixels(c.getImageData(0, 0, canvas.width, canvas.height).data))
      } catch (e) {
        reject(e as Error)
      }
    }
    img.onerror = () => {
      clearTimeout(timer)
      reject(new Error('The desktop app is not running.'))
    }
    img.src = url
  })
}

/**
 * The desktop app's font inventory, or `null` when it cannot be had.
 *
 * `null` covers every reason alike — the app is not running, is too old to
 * have the listener, refused this origin, or sent something unreadable —
 * because the caller does the same thing each time: fall back to probing and
 * say so. Never throws.
 *
 * `wanted` is the deck's font names; as with the native inventory, face names
 * come back only for the families those names reach.
 */
export async function helperInventory(wanted: string[], timeoutMs = 5000): Promise<FontInventory | null> {
  if (typeof Image === 'undefined' || typeof document === 'undefined') return null
  try {
    // A different URL every time: the answer changes when a font is installed,
    // and an image is the most eagerly cached thing a page can ask for.
    const stamp = Date.now().toString(36)
    const replies = await Promise.all(
      helperQueries(wanted).map((q) => loadReply(`${ENDPOINT}?${q}${q ? '&' : ''}t=${stamp}`, timeoutMs)),
    )
    const families = new Set<string>()
    const faces = new Set<string>()
    const files: Array<{ family: string; path: string }> = []
    for (const r of replies) {
      for (const f of r.families) families.add(f)
      for (const f of r.faces) faces.add(f)
      if (Array.isArray(r.familyFiles)) files.push(...r.familyFiles)
    }
    return { method: 'native', families, faces, adobeSynced: adobeSyncedFamilies(files) }
  } catch {
    return null
  }
}
