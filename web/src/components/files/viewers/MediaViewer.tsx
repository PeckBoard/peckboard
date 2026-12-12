/**
 * Video and audio: native elements on inline media grants. A failing link
 * (403 after expiry, 409 after a change) gets one new grant; when the file
 * changes the new grant is loaded and the playback position restored if the
 * new file is at least that long.
 */
import { useEffect, useRef, useState } from 'react'
import { formatSize } from '../../../lib/filesUtil'
import { useGrantUrl } from './useGrant'
import { VIcon } from './ViewerIcons'
import { DownloadButton, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

function clock(s: number): string {
  if (!Number.isFinite(s)) return '–'
  // Short clips show tenths ("0:00.6"), longer ones whole seconds.
  if (s < 10) return `0:0${s.toFixed(1)}`
  const m = Math.floor(s / 60)
  const sec = Math.floor(s % 60)
  return `${m}:${String(sec).padStart(2, '0')}`
}

function useMediaElement(props: ViewerProps) {
  const { file, stat, batcher } = props
  const g = useGrantUrl(batcher, file.path, stat.generation)
  const pos = useRef(0)
  const [duration, setDuration] = useState<number | null>(null)
  const handlers = {
    onTimeUpdate: (e: { currentTarget: HTMLMediaElement }) => {
      pos.current = e.currentTarget.currentTime
    },
    onLoadedMetadata: (e: { currentTarget: HTMLMediaElement }) => {
      const el = e.currentTarget
      setDuration(el.duration)
      if (pos.current > 0 && Number.isFinite(el.duration) && el.duration >= pos.current) {
        el.currentTime = pos.current
      }
    },
    onError: g.onMediaError,
  }
  return { g, duration, handlers }
}

export default function MediaViewer(props: ViewerProps) {
  const isVideo = props.stat.class === 'video'
  const { g, duration, handlers } = useMediaElement(props)
  const { mode, file, onInfo, onDownload, stat } = props

  useEffect(() => {
    if (duration !== null && mode === 'full') onInfo(clock(duration))
  }, [duration, mode, onInfo])

  if (g.error) {
    return mode === 'preview' ? (
      <div className="fb-pv fbv-pv-box fbv-pv-msg">{g.error}</div>
    ) : (
      <ViewerState kind="error" action={<DownloadButton onDownload={onDownload} />}>
        {g.error}
      </ViewerState>
    )
  }

  if (isVideo) {
    const video = g.url ? (
      <video
        src={g.url}
        controls
        preload="metadata"
        playsInline
        data-testid={mode === 'full' ? 'files-video' : 'files-preview-video'}
        {...handlers}
      />
    ) : null
    return mode === 'preview' ? (
      <div className="fb-pv fbv-pv-ratio fbv-pv-video">{video}</div>
    ) : (
      <div className="fbv-player">{video ?? <ViewerState kind="loading" />}</div>
    )
  }

  const audio = g.url ? (
    <audio
      src={g.url}
      controls
      preload="metadata"
      data-testid={mode === 'full' ? 'files-audio' : 'files-preview-audio'}
      {...handlers}
    />
  ) : null
  if (mode === 'preview') return <div className="fb-pv fbv-pv-box fbv-pv-audio">{audio}</div>
  return (
    <div className="fbv-audio-wrap">
      <div className="fbv-audio-card">
        <div className="fbv-audio-top">
          <span className="fbv-art-note">
            <VIcon name="note" />
          </span>
          <div>
            <h3>{file.entry.name}</h3>
            <p>
              {stat.mime || 'Audio'}
              {duration !== null && Number.isFinite(duration) ? ` · ${clock(duration)}` : ''} ·{' '}
              {formatSize(stat.entry.size)}
            </p>
          </div>
        </div>
        {audio ?? <ViewerState kind="loading" />}
        <div className="fbv-audio-ctrl">
          <span className="fbv-sp" />
          <DownloadButton onDownload={onDownload} />
        </div>
      </div>
    </div>
  )
}
