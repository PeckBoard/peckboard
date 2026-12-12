/**
 * CSV / TSV: the first 1 MiB read as text windows, joined, parsed with
 * quoted and multi-line fields; the first 200 records shown as a table with
 * the first record as the header row.
 */
import { useEffect, useMemo } from 'react'
import { CSV_MAX_RECORDS, PREVIEW_WINDOW, TEXT_WINDOW, csvDelimiter, parseCsv } from './viewerUtil'
import { useTextWindows } from './useTextWindows'
import { DownloadButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

/** A cell holding only a number is right-aligned. */
const NUMERIC = /^-?[\d,]*\.?\d+(e[+-]?\d+)?%?$/i

export default function CsvViewer(props: ViewerProps) {
  return props.mode === 'preview' ? <CsvPreview {...props} /> : <CsvFull {...props} />
}

function CsvPreview({ folderId, file, stat }: ViewerProps) {
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: PREVIEW_WINDOW,
  })
  const parsed = useMemo(
    () =>
      parseCsv(tw.text, {
        delimiter: csvDelimiter(file.entry.name),
        maxRecords: 8,
        complete: tw.next === null,
      }),
    [tw.text, tw.next, file.entry.name],
  )
  if (!tw.ready) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
  const [head, ...rows] = parsed.records
  return (
    <div className="fb-pv fbv-pv-box fbv-pv-scroll" data-testid="files-preview-csv">
      <table className="fbv-pv-table">
        {head && (
          <thead>
            <tr>
              {head.slice(0, 4).map((h, i) => (
                <th key={i}>{h}</th>
              ))}
            </tr>
          </thead>
        )}
        <tbody>
          {rows.slice(0, 7).map((r, k) => (
            <tr key={k}>
              {r.slice(0, 4).map((c, i) => (
                <td key={i}>{c}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function CsvFull({ folderId, file, stat, onInfo, onDownload }: ViewerProps) {
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: TEXT_WINDOW,
  })
  const complete = tw.next === null
  const parsed = useMemo(
    () =>
      parseCsv(tw.text, {
        delimiter: csvDelimiter(file.entry.name),
        // Header row plus 200 data records.
        maxRecords: CSV_MAX_RECORDS + 1,
        complete,
      }),
    [tw.text, complete, file.entry.name],
  )
  const [head, ...rows] = parsed.records
  const cols = Math.max(head?.length ?? 0, ...rows.map((r) => r.length))
  const numeric = useMemo(
    () =>
      Array.from(
        { length: cols },
        (_, i) =>
          rows.length > 0 &&
          rows.every((r) => r[i] === undefined || r[i] === '' || NUMERIC.test(r[i].trim())),
      ),
    [rows, cols],
  )
  useEffect(() => {
    if (tw.ready) {
      onInfo(
        `${parsed.cut ? 'over ' : ''}${rows.length.toLocaleString('en-US')} rows · ${cols} columns`,
      )
    }
  }, [tw.ready, parsed.cut, rows.length, cols, onInfo])

  if (tw.error && !tw.ready) return <ViewerState kind="error">{tw.error}</ViewerState>
  if (!tw.ready) return <ViewerState kind="loading" />
  if (!head) return <ViewerState kind="empty">This table is empty.</ViewerState>

  const sep = csvDelimiter(file.entry.name) === '\t' ? 'Tab separated' : 'Comma separated'
  return (
    <>
      <Note
        icon="table"
        testId="files-csv-note"
        actions={<DownloadButton onDownload={onDownload} />}
      >
        {parsed.cut ? (
          <>
            Showing the first <b>{rows.length.toLocaleString('en-US')} rows</b>
            {complete ? '' : ' of the first 1 MB'}. The table is cut here.
          </>
        ) : (
          <>
            <b>{rows.length.toLocaleString('en-US')} rows</b>.
          </>
        )}{' '}
        {sep}, {cols} columns, first row used as the header.
      </Note>
      <div className="fbv-tbl-wrap" tabIndex={0} aria-label="CSV preview" data-testid="files-csv">
        <table className="fbv-tbl">
          <thead>
            <tr>
              <th className="fbv-idx">#</th>
              {Array.from({ length: cols }, (_, i) => (
                <th key={i} className={numeric[i] ? 'fbv-n' : undefined}>
                  {head[i] ?? ''}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((r, k) => (
              <tr key={k}>
                <td className="fbv-idx">{k + 1}</td>
                {Array.from({ length: cols }, (_, i) => (
                  <td key={i} className={numeric[i] ? 'fbv-n' : undefined}>
                    {r[i] ?? ''}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  )
}
