/** Zip archives: the entry list as an indented tree. Nothing is extracted. */
import { useEffect, useState } from 'react'
import { listArchive, type ArchiveResponse } from '../../../lib/folderFiles'
import { formatSize } from '../../../lib/filesUtil'
import { FileGlyph, FolderGlyph } from '../FilesIcons'
import { DownloadButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

interface Loaded {
  ident: string
  data: ArchiveResponse | null
  error: string | null
}

function useArchive(folderId: string, tree: string, path: string, generation: string) {
  const ident = `${tree}\0${path}\0${generation}`
  const [res, setRes] = useState<Loaded>({ ident: '', data: null, error: null })
  useEffect(() => {
    const ctl = new AbortController()
    listArchive(folderId, tree, path, ctl.signal).then(
      (data) => setRes({ ident, data, error: null }),
      (e: unknown) => {
        if (ctl.signal.aborted) return
        setRes({
          ident,
          data: null,
          error: e instanceof Error ? e.message : 'Could not list this archive',
        })
      },
    )
    return () => ctl.abort()
  }, [folderId, tree, path, ident])
  return res.ident === ident ? res : null
}

function nameOf(p: string): { depth: number; name: string; dir: boolean } {
  const dir = p.endsWith('/')
  const parts = p.replace(/\/$/, '').split('/')
  return { depth: parts.length - 1, name: parts[parts.length - 1], dir }
}

export default function ArchiveViewer({
  folderId,
  file,
  stat,
  mode,
  onInfo,
  onDownload,
}: ViewerProps) {
  const res = useArchive(folderId, file.tree, file.path, stat.generation)
  const entries = res?.data?.entries ?? []
  useEffect(() => {
    if (res?.data && mode === 'full') {
      onInfo(`${res.data.entries.length.toLocaleString('en-US')} entries`)
    }
  }, [res, mode, onInfo])

  if (mode === 'preview') {
    if (!res) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
    if (res.error) return <div className="fb-pv fbv-pv-box fbv-pv-msg">{res.error}</div>
    const files = entries.filter((e) => !e.dir)
    return (
      <div className="fb-pv fbv-pv-box" data-testid="files-preview-archive">
        <ul className="fbv-pv-list">
          {files.slice(0, 7).map((e, i) => (
            <li key={i}>
              <span>{e.path}</span>
              <span>{formatSize(e.size)}</span>
            </li>
          ))}
          {files.length > 7 && (
            <li>
              <span className="fbv-muted">+ {files.length - 7} more</span>
              <span />
            </li>
          )}
        </ul>
      </div>
    )
  }

  if (!res) return <ViewerState kind="loading" />
  if (res.error) {
    return (
      <ViewerState kind="error" action={<DownloadButton onDownload={onDownload} />}>
        {res.error}. Only zip archives can be listed.
      </ViewerState>
    )
  }
  const data = res.data
  if (data && data.entries.length === 0 && data.note) {
    // The server could not list it (not a zip, ZIP64, too large, damaged).
    return (
      <ViewerState kind="empty" action={<DownloadButton onDownload={onDownload} />}>
        {data.note}. Only zip archives can be listed.
      </ViewerState>
    )
  }
  const total = entries.reduce((n, e) => n + e.size, 0)
  const packed = entries.reduce((n, e) => n + e.compressed, 0)
  return (
    <>
      <Note
        icon="archive"
        testId="files-archive-note"
        actions={<DownloadButton onDownload={onDownload} />}
      >
        <b>{entries.length.toLocaleString('en-US')} entries</b>
        {data?.truncated ? ' (list cut at 5,000)' : ''} · {formatSize(total)} uncompressed ·{' '}
        {formatSize(packed)} compressed. The archive is listed, not extracted.
        {data?.note ? ` ${data.note}` : ''}
      </Note>
      <div
        className="fbv-tbl-wrap"
        tabIndex={0}
        aria-label="Archive entries"
        data-testid="files-archive"
      >
        <table className="fbv-tbl">
          <thead>
            <tr>
              <th>Name</th>
              <th className="fbv-n">Size</th>
              <th className="fbv-n">Compressed</th>
              <th className="fbv-n">Ratio</th>
            </tr>
          </thead>
          <tbody>
            {entries.map((e, i) => {
              const n = nameOf(e.path)
              const isDir = e.dir || n.dir
              const ratio =
                !isDir && e.size > 0
                  ? Math.max(0, Math.round((1 - e.compressed / e.size) * 100))
                  : null
              return (
                <tr key={i}>
                  <td>
                    <span className="fbv-zip-name" style={{ paddingLeft: n.depth * 18 }}>
                      {isDir ? (
                        <FolderGlyph />
                      ) : (
                        <FileGlyph entry={{ name: n.name, class_hint: null }} />
                      )}
                      {n.name}
                      {isDir ? '/' : ''}
                    </span>
                  </td>
                  <td className="fbv-n">{isDir ? '—' : formatSize(e.size)}</td>
                  <td className="fbv-n">{isDir ? '—' : formatSize(e.compressed)}</td>
                  <td className="fbv-n">{ratio === null ? '' : `${ratio}%`}</td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </>
  )
}
