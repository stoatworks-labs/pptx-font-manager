import { describe, it, expect } from 'vitest'
import { decodeHelperPixels, helperQueries } from '../src/platform/helper'

/**
 * The add-in reads the desktop app's reply off a canvas, so what reaches
 * `decodeHelperPixels` is RGBA. `pixels` lays a payload out the way
 * `src-tauri/src/helper.rs` does — length, payload, zero padding, three bytes
 * a pixel — and adds the opaque alpha a canvas would.
 *
 * What this cannot cover is the webview itself: that a WKWebView loads the
 * image from an https page and hands the pixels back unchanged. That was
 * checked by hand against the real listener; see the note in AGENTS.md.
 */
function pixels(payload: Uint8Array, width = 256): Uint8Array {
  const data = new Uint8Array(4 + payload.length)
  new DataView(data.buffer).setUint32(0, payload.length)
  data.set(payload, 4)
  const rows = Math.max(1, Math.ceil(data.length / (width * 3)))
  const rgba = new Uint8Array(width * rows * 4)
  for (let p = 0; p < width * rows; p++) {
    rgba[p * 4] = data[p * 3] ?? 0
    rgba[p * 4 + 1] = data[p * 3 + 1] ?? 0
    rgba[p * 4 + 2] = data[p * 3 + 2] ?? 0
    rgba[p * 4 + 3] = 255
  }
  return rgba
}

const json = (value: unknown) => new TextEncoder().encode(JSON.stringify(value))

describe('decodeHelperPixels', () => {
  it('reads a reply back out of the pixels', () => {
    const reply = {
      protocol: 1,
      families: ['Aptos', 'Segoe UI', 'Ünïcode ✓', ...Array.from({ length: 3000 }, (_, i) => `Family ${i}`)],
      faces: ['Aptos Display', 'Aptos-Bold'],
      familyFiles: [{ family: 'Aptos', path: '/Library/Fonts/Aptos.ttf' }],
    }
    expect(decodeHelperPixels(pixels(json(reply)))).toEqual(reply)
  })

  it('does not care how wide the image is', () => {
    const reply = { protocol: 1, families: ['Gill Sans'], faces: [] }
    expect(decodeHelperPixels(pixels(json(reply), 7))).toEqual(reply)
  })

  it('passes on an error the app reported', () => {
    expect(() => decodeHelperPixels(pixels(json({ protocol: 1, error: 'Could not list installed font families' })))).toThrow(
      /Could not list/,
    )
  })

  it('refuses a reply from a newer protocol rather than guessing', () => {
    expect(() => decodeHelperPixels(pixels(json({ protocol: 2, families: [], faces: [] })))).toThrow(/newer/)
  })

  it('refuses anything that is not a reply', () => {
    expect(() => decodeHelperPixels(new Uint8Array(0))).toThrow()
    // A length that runs off the end of the image.
    const lying = pixels(json({ protocol: 1, families: [], faces: [] }))
    lying[0] = 0x7f
    expect(() => decodeHelperPixels(lying)).toThrow(/shorter/)
    // An ordinary picture: no length, no JSON.
    expect(() => decodeHelperPixels(new Uint8Array(256 * 4).fill(255))).toThrow()
    expect(() => decodeHelperPixels(pixels(json({ protocol: 1 })))).toThrow(/no font list/)
    expect(() => decodeHelperPixels(pixels(json(null)))).toThrow()
  })
})

describe('helperQueries', () => {
  it('sends each name once, encoded', () => {
    expect(helperQueries(['Segoe UI Black', ' Segoe UI Black ', 'Aptos', ''])).toEqual(['wanted=Segoe%20UI%20Black&wanted=Aptos'])
  })

  it('still asks when the deck names nothing', () => {
    expect(helperQueries([])).toEqual([''])
  })

  it('splits a long list instead of sending one enormous URL', () => {
    const names = Array.from({ length: 800 }, (_, i) => `A Fairly Long Font Family Name ${i}`)
    const queries = helperQueries(names)
    expect(queries.length).toBeGreaterThan(1)
    for (const q of queries) expect(q.length).toBeLessThanOrEqual(6000)
    expect(queries.flatMap((q) => q.split('&')).length).toBe(800)
  })
})
