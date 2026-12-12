import { test, expect } from '../harness'
import {
  ancestorsOf,
  baseName,
  blockedReason,
  buildFilesUrl,
  canOpen,
  compareNames,
  formatModified,
  formatSize,
  isWithin,
  joinPath,
  listingRowId,
  moveIndex,
  normalizeTypedPath,
  parentPath,
  parseFilesLocation,
  searchRowId,
  SlotOrder,
  sortEntries,
  typeLabel,
  visibleEntries,
  wantsThumbnail,
} from '../../src/lib/filesUtil'
import type { Entry } from '../../src/lib/folderFiles'

/**
 * Pure-logic tests for the file browser helpers (`web/src/lib/filesUtil.ts`).
 * No vitest in `web/`, so these run in Playwright — no page, no server.
 */

function entry(name: string, over: Partial<Entry> = {}): Entry {
  return {
    name,
    key: `u:${name}`,
    kind: 'file',
    size: 0,
    mtime_ms: 0,
    hidden: name.startsWith('.'),
    class_hint: null,
    ...over,
  }
}

test('paths: join, parent, base name, ancestors, within', () => {
  expect(joinPath('', 'a')).toBe('a')
  expect(joinPath('a/b', 'c')).toBe('a/b/c')
  expect(parentPath('a/b/c')).toBe('a/b')
  expect(parentPath('a')).toBe('')
  expect(baseName('a/b/c.txt')).toBe('c.txt')
  expect(ancestorsOf('a/b/c')).toEqual(['', 'a', 'a/b'])
  expect(ancestorsOf('')).toEqual([])
  expect(isWithin('a/b', 'a')).toBe(true)
  expect(isWithin('ab', 'a')).toBe(false)
  expect(isWithin('x', '')).toBe(true)
})

test('normalizeTypedPath trims slashes and dots, refuses .. and .git', () => {
  expect(normalizeTypedPath('/src//ui/')).toBe('src/ui')
  expect(normalizeTypedPath('./src/./lib')).toBe('src/lib')
  expect(normalizeTypedPath('src\\win')).toBe('src/win')
  expect(normalizeTypedPath('/')).toBe('')
  expect(normalizeTypedPath('../etc')).toBeNull()
  expect(normalizeTypedPath('src/../../x')).toBeNull()
  expect(normalizeTypedPath('repo/.GIT/config')).toBeNull()
})

test('page URL round-trips directory, worktree, search and section', () => {
  const loc = {
    folderId: 'f1',
    dir: 'src/my dir/ü',
    worktree: '.peckboard/worktrees/abcd1234',
    q: 'main rs',
    view: 'images' as const,
  }
  const url = buildFilesUrl(loc)
  expect(url).toBe(
    '/folders/f1/files/src/my%20dir/%C3%BC?worktree=.peckboard%2Fworktrees%2Fabcd1234&q=main+rs&view=images',
  )
  const u = new URL(url, 'http://x')
  expect(parseFilesLocation(u.pathname, u.search)).toEqual(loc)

  expect(buildFilesUrl({ folderId: 'f1', dir: '', worktree: '', q: '', view: null })).toBe(
    '/folders/f1/files',
  )
  expect(parseFilesLocation('/folders/f1/files', '')).toEqual({
    folderId: 'f1',
    dir: '',
    worktree: '',
    q: '',
    view: null,
  })
  // Not a files page; unknown section ignored; `..` in the path dropped.
  expect(parseFilesLocation('/folders/f1/repos', '')).toBeNull()
  expect(parseFilesLocation('/folders/f1/files', '?view=bogus')?.view).toBeNull()
  expect(parseFilesLocation('/folders/f1/files/a/../b', '')?.dir).toBe('')
})

test('sortEntries: folders first, natural names, leading dot ignored, size and modified', () => {
  const list = [
    entry('b10.txt', { size: 5, mtime_ms: 3 }),
    entry('b2.txt', { size: 50, mtime_ms: 1 }),
    entry('.env', { size: 1, mtime_ms: 2 }),
    entry('src', { kind: 'dir', key: 'u:src' }),
    entry('Assets', { kind: 'dir', key: 'u:Assets' }),
  ]
  expect(sortEntries(list, 'name', 1).map((e) => e.name)).toEqual([
    'Assets',
    'src',
    'b2.txt',
    'b10.txt',
    '.env',
  ])
  expect(sortEntries(list, 'name', -1).map((e) => e.name)).toEqual([
    'src',
    'Assets',
    '.env',
    'b10.txt',
    'b2.txt',
  ])
  expect(sortEntries(list, 'size', 1).map((e) => e.name)).toEqual([
    'Assets',
    'src',
    '.env',
    'b10.txt',
    'b2.txt',
  ])
  expect(
    sortEntries(list, 'size', -1)
      .map((e) => e.name)
      .slice(2),
  ).toEqual(['b2.txt', 'b10.txt', '.env'])
  // Newest first for "modified" ascending.
  expect(
    sortEntries(list, 'modified', 1)
      .map((e) => e.name)
      .slice(2),
  ).toEqual(['b10.txt', '.env', 'b2.txt'])
  expect(compareNames('.env', 'env')).not.toBe(0)
})

test('visibleEntries hides dot-files unless asked', () => {
  const list = [entry('.git-keep'), entry('a')]
  expect(visibleEntries(list, false).map((e) => e.name)).toEqual(['a'])
  expect(visibleEntries(list, true)).toHaveLength(2)
})

test('labels: size, modified, type', () => {
  expect(formatSize(0)).toBe('0 B')
  expect(formatSize(812)).toBe('812 B')
  expect(formatSize(2458)).toBe('2.4 KB')
  expect(formatSize(13 * 1024 * 1024)).toBe('13 MB')
  expect(formatSize(1.25 * 1024 ** 3)).toBe('1.3 GB')
  const now = Date.UTC(2026, 11, 12, 12, 0, 0)
  expect(formatModified(now - 10_000, now)).toBe('Just now')
  expect(formatModified(now - 5 * 60_000, now)).toBe('5 min ago')
  expect(formatModified(now - 3 * 3_600_000, now)).toBe('3 h ago')
  expect(formatModified(now - 30 * 3_600_000, now)).toBe('Yesterday')
  expect(formatModified(now - 4 * 86_400_000, now)).toBe('4 days ago')
  expect(formatModified(0, now)).toBe('—')
  expect(typeLabel(entry('main.rs'))).toBe('Rust source')
  expect(typeLabel(entry('src', { kind: 'dir' }))).toBe('Folder')
  expect(typeLabel(entry('weird.xyz', { class_hint: 'image' }))).toBe('Image')
  expect(typeLabel(entry('noext'))).toBe('File')
  expect(typeLabel(entry('link', { kind: 'symlink' }))).toBe('Link')
})

test('what may be opened, and what gets a thumbnail', () => {
  expect(canOpen(entry('a'))).toBe(true)
  expect(canOpen(entry('d', { kind: 'dir' }))).toBe(true)
  expect(canOpen(entry('l', { kind: 'symlink' }))).toBe(false)
  expect(canOpen(entry('p', { kind: 'other' }))).toBe(false)
  expect(canOpen(entry('x', { unsupported: true }))).toBe(false)
  expect(blockedReason(entry('l', { kind: 'symlink' }))).toBe('Link, not followed')
  expect(blockedReason(entry('a'))).toBeNull()
  expect(wantsThumbnail(entry('a.png', { class_hint: 'image', size: 1000 }))).toBe(true)
  expect(wantsThumbnail(entry('a.png', { class_hint: 'image', size: 6 * 1024 * 1024 }))).toBe(false)
  expect(wantsThumbnail(entry('a.rs', { class_hint: 'code' }))).toBe(false)
})

test('row identities never collide between listing and search, or across trees', () => {
  expect(listingRowId('', 'a', 'u:b')).not.toBe(listingRowId('t', 'a', 'u:b'))
  expect(listingRowId('', 'a', 'u:b')).not.toBe(searchRowId('', 'a/b'))
  expect(searchRowId('', 'a/b')).not.toBe(searchRowId('wt', 'a/b'))
})

test('SlotOrder: only the newest request for the same tree and path applies', () => {
  const order = new SlotOrder()
  const first = order.begin('dir:a', 'tree1/a')
  const second = order.begin('dir:a', 'tree1/a')
  const other = order.begin('dir:b', 'tree1/b')
  expect(order.isCurrent(first, 'tree1/a')).toBe(false)
  expect(order.isCurrent(second, 'tree1/a')).toBe(true)
  // The slot now shows another tree: the answer is stale.
  expect(order.isCurrent(second, 'tree2/a')).toBe(false)
  expect(order.isCurrent(other, 'tree1/b')).toBe(true)
  order.cancel('dir:b')
  expect(order.isCurrent(other, 'tree1/b')).toBe(false)
  const third = order.begin('dir:a', 'tree1/a')
  order.cancelAll()
  expect(order.isCurrent(third, 'tree1/a')).toBe(false)
})

test('moveIndex walks a grid and a list', () => {
  // 10 items, 4 columns.
  expect(moveIndex('ArrowRight', 0, 10, 4)).toBe(1)
  expect(moveIndex('ArrowDown', 1, 10, 4)).toBe(5)
  expect(moveIndex('ArrowDown', 7, 10, 4)).toBe(7)
  expect(moveIndex('ArrowUp', 2, 10, 4)).toBe(2)
  expect(moveIndex('ArrowLeft', 0, 10, 4)).toBe(0)
  expect(moveIndex('End', 3, 10, 4)).toBe(9)
  expect(moveIndex('Home', 9, 10, 4)).toBe(0)
  // Nothing selected yet: any move lands on the first item (End on the last).
  expect(moveIndex('ArrowDown', -1, 10, 4)).toBe(0)
  expect(moveIndex('End', -1, 10, 4)).toBe(9)
  // List: left / right do nothing.
  expect(moveIndex('ArrowRight', 3, 10, 1)).toBe(3)
  expect(moveIndex('ArrowDown', 3, 10, 1)).toBe(4)
  expect(moveIndex('ArrowDown', 0, 0, 1)).toBe(-1)
})
