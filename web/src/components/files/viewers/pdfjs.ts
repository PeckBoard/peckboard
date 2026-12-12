/**
 * Lazy pdf.js. The library and its worker are same-origin assets emitted by
 * the Vite build (the worker through `?url`, never a blob or data URL), so
 * they run under the app's `script-src 'self'` / `worker-src` fallback
 * without touching `src/security.rs`. pdf.js 6 has no eval path; Wasm
 * decoders are switched off (`useWasm: false`) and nothing but a canvas is
 * drawn (no text or annotation layer).
 */
import type * as PdfjsLib from 'pdfjs-dist'

export type Pdfjs = typeof PdfjsLib
export type PdfDocument = Awaited<ReturnType<Pdfjs['getDocument']>['promise']>

let loading: Promise<Pdfjs> | null = null

export function loadPdfjs(): Promise<Pdfjs> {
  if (!loading) {
    loading = Promise.all([
      import('pdfjs-dist'),
      import('pdfjs-dist/build/pdf.worker.min.mjs?url'),
    ]).then(
      ([lib, worker]) => {
        lib.GlobalWorkerOptions.workerSrc = worker.default
        return lib
      },
      (e: unknown) => {
        loading = null
        throw e
      },
    )
  }
  return loading
}

export interface OpenedPdf {
  doc: PdfDocument
  /** Abort loading and stop the document's worker. */
  destroy: () => void
}

/** Open a PDF from its bytes. */
export async function openPdf(data: ArrayBuffer): Promise<OpenedPdf> {
  const lib = await loadPdfjs()
  const task = lib.getDocument({
    data: new Uint8Array(data),
    useWasm: false,
    enableXfa: false,
    stopAtErrors: false,
    verbosity: 0,
  })
  const destroy = () => void task.destroy().catch(() => {})
  try {
    return { doc: await task.promise, destroy }
  } catch (e) {
    destroy()
    throw e
  }
}
