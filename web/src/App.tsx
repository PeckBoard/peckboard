import { lazy, Suspense, useEffect, useState, useMemo, useCallback, useRef } from 'react'
import { createPortal } from 'react-dom'
import { useAuthStore, authedFetch } from './store/auth'
import type { Announcement } from './types/api'
import { useUiStore } from './store/ui'
import { useWsStore } from './store/ws'
import { useSessionsStore } from './store/sessions'
import { useProjectsStore } from './store/projects'
import { useFoldersStore } from './store/folders'
import LoginModal from './components/LoginModal'
import SessionWorkspace from './components/SessionWorkspace'
import ViewsPage, { NewViewModal } from './components/ViewsPage'
import type { MenuItem } from './components/Dropdown'
import SessionTodosView from './components/SessionTodosView'
import List from './components/List'
import ListViewHeader from './components/ListViewHeader'
import ProjectList from './components/ProjectList'
import KanbanBoard from './components/KanbanBoard'
import ProjectTodosView from './components/ProjectTodosView'
import SettingsPage from './components/SettingsPage'
import PluginPanelModal from './components/PluginPanelModal'
import PluginFullPage from './components/PluginFullPage'
import PluginConsentHost from './components/PluginConsentDialog'
import { PluginIcon } from './components/PluginIcon'
import NewSessionModal from './components/NewSessionModal'
import ShortcutsModal from './components/ShortcutsModal'
import NewProjectModal from './components/NewProjectModal'
import FoldersPage from './components/ManageFoldersModal'
import RepoBrowserPage from './components/RepoBrowserPage'
import ConfirmDialog from './components/ConfirmDialog'
import RenameModal from './components/RenameModal'
import SessionMemoryModal from './components/SessionMemoryModal'
import SessionSkillsModal from './components/skills/SessionSkillsModal'
import ReportBrowser from './components/ReportBrowser'
import ReportView from './components/ReportView'
import PlanView from './components/PlanView'
import MockupPane from './components/MockupPane'
import ReviewListView from './components/review/ReviewListView'
import ReviewView from './components/review/ReviewView'
import { popOutTerminal, useTerminalsStore } from './store/terminals'
// Terminals pull in xterm.js; load them on first use, not with the app.
const TerminalsPage = lazy(() => import('./components/terminal/TerminalsPage'))
const TerminalView = lazy(() => import('./components/terminal/TerminalView'))
const NewTerminalModal = lazy(() => import('./components/terminal/NewTerminalModal'))
const AddToViewModal = lazy(() => import('./components/terminal/AddToViewModal'))
const AssistantPage = lazy(() => import('./components/assistant/AssistantPage'))
const FilesPage = lazy(() => import('./components/files/FilesPage'))
import RepeatingTasksView from './components/RepeatingTasksView'
import EmptyState from './components/EmptyState'
import GettingStarted from './components/GettingStarted'
import WelcomePage from './components/WelcomePage'
import { useGettingStartedStore } from './store/gettingStarted'
import AgentsView from './components/AgentsView'
import UsageDashboard from './components/UsageDashboard'
import ChangePasswordModal from './components/ChangePasswordModal'
import SetupWizard, { type SetupProgress } from './components/SetupWizard'
import TabBar from './components/TabBar'
import { useMediaQuery } from './hooks/useMediaQuery'
import {
  parseReportTabId,
  reportTabId,
  tabIcons,
  type TabKindHandler,
  type TabKindRegistry,
} from './components/tabKinds'
import { useRepeatingTasksStore } from './store/repeatingTasks'
import ErrorBoundary from './components/ErrorBoundary'
import AskpassDialog from './components/AskpassDialog'
import EnvUnlockDialog from './components/EnvUnlockDialog'
import SoundsListener from './components/SoundsListener'
import WhatsNew from './components/WhatsNew'
import VoiceDock, { VoiceListenButton } from './components/VoiceDock'
import { useVoiceStore } from './store/voice'
import ConnectionBanner from './components/ConnectionBanner'
import RestartPendingBanner from './components/RestartPendingBanner'
import { startTabsAutoSync, useTabsStore, type TabType } from './store/tabs'
import { parseUiNavigate, useVoiceNavStore, UI_PAGE_VIEWS } from './voice/navigation'
import Toast from './components/Toast'
import MarketplaceNotices from './components/marketplace/MarketplaceNotices'
import './App.css'

type View =
  | 'sessions'
  | 'repeatingTasks'
  | 'projects'
  | 'usage'
  | 'folders'
  | 'reports'
  | 'settings'
  | 'pluginPage'
  | 'plan'
  | 'docReview'
  | 'agents'
  | 'assistant'
  | 'views'
  | 'terminals'
  | 'welcome'

/** A UI page a loaded plugin contributes, surfaced as a user-menu link.
 * Generic: the host renders whatever panels a plugin declares (from the
 * `/api/plugins` catalog) and embeds the plugin-served page in an iframe;
 * it knows nothing plugin-specific. Mirrors the backend `UiPanel`. */
interface UiPanel {
  plugin: string
  id: string
  title: string
  path: string
  /** The plugin's manifest asks for `ui.popups`. */
  popups?: boolean
}

/** A left-rail entry a plugin contributes (from the `/api/plugins` catalog).
 *  Generic: the host renders a rail button and opens the plugin-served `path`
 *  in the same sandboxed iframe panels use. Mirrors the backend
 *  `SidebarItemEntry`. The `icon` (optional inline SVG) is rendered after
 *  strict allowlist sanitization (see components/PluginIcon.tsx); a missing
 *  or rejected icon falls back to a generic placeholder. */
interface SidebarItem {
  plugin: string
  id: string
  label: string
  icon?: string | null
  path: string
  /** folder_items only: the page acts on one git repo — folder-level
   *  surfaces skip it; the repo browser offers it per repo row. */
  repo_scoped?: boolean
  /** The plugin's manifest asks for `ui.popups`. */
  popups?: boolean
}

/** Sub-view for an active session or project — 'chat' (the default
 *  ChatView / KanbanBoard), 'todos' (the dedicated *TodosView reachable at
 *  /{sessions,projects}/{id}/todos), or `plugin:<itemId>` for a full-page
 *  plugin view contributed via the manifest's project_items/session_items
 *  (reachable at /{sessions,projects}/{id}/plugin/<itemId>). */
type SessionSub = 'chat' | 'todos' | 'repos' | 'files' | `plugin:${string}`

/** The plugin item id encoded in a `plugin:<itemId>` sub, or null. */
function pluginSubItemId(sub: SessionSub): string | null {
  return sub.startsWith('plugin:') ? sub.slice('plugin:'.length) : null
}

/** Parse the current URL pathname into a view, optional active ID, an
 *  optional sub-view (only meaningful when `view` is 'sessions' or
 *  'projects'), and an optional Settings sub-page hint for the routes
 *  that deep-link into Settings (`/plugins`, `/plugin-settings`, `/plugin-registry`).
 *
 *  For the reports view, `activeId` is the encoded `<folder>/<file>`
 *  pair the user is reading (the same id used as the report tab's
 *  `item_id`). It's `null` on `/reports` (browser/index). */
function parseRoute(): {
  view: View
  activeId: string | null
  sub: SessionSub
  settingsSub?: string | null
} {
  const path = window.location.pathname
  const segments = path.split('/').filter(Boolean)
  const first = segments[0] || 'sessions'
  const id = segments[1] || null
  const third = segments[2] || null
  const fourth = segments[3] || null

  // `/{sessions,projects}/<id>/todos` or `.../plugin/<itemId>`; else chat.
  const subFor = (): SessionSub => {
    if (third === 'todos') return 'todos'
    if (third === 'plugin' && fourth) return `plugin:${fourth}`
    return 'chat'
  }

  switch (first) {
    case 'sessions':
      return {
        view: 'sessions',
        activeId: id,
        sub: subFor(),
      }
    case 'projects':
      return {
        view: 'projects',
        activeId: id,
        sub: subFor(),
      }
    case 'welcome':
      return { view: 'welcome', activeId: null, sub: 'chat' }
    case 'usage':
      return { view: 'usage', activeId: null, sub: 'chat' }
    case 'repeating-tasks':
      return { view: 'repeatingTasks', activeId: id, sub: 'chat' }
    case 'views':
      // `/views` — saved multi-session views; `/views/<id>` — one view.
      return { view: 'views', activeId: id, sub: 'chat' }
    case 'agents':
      return { view: 'agents', activeId: null, sub: 'chat' }
    case 'assistant':
      // ASSISTANT_ROUTE (`voice/assistantContract.ts`): the full-page voice view.
      return { view: 'assistant', activeId: null, sub: 'chat' }
    case 'folders':
      // `/folders` — the folder list; `/folders/<folderId>/plugin/<itemId>` — a
      // folder-scoped plugin page, same shape as the project/session routes;
      // `/folders/<folderId>/repos` — the folder's repo browser + diff viewers;
      // `/folders/<folderId>/files[/<dir…>]` — the file browser (FilesPage owns
      // the rest of the path and the query).
      return {
        view: 'folders',
        activeId: id,
        sub: third === 'repos' ? 'repos' : third === 'files' ? 'files' : subFor(),
      }
    case 'settings':
      // `/settings/<sub>` deep-links a specific sub-page; bare `/settings`
      // lands on the default page (SettingsPage validates the id).
      // `/settings/voice` is the Assistant page's old URL.
      return {
        view: 'settings',
        activeId: null,
        sub: 'chat',
        settingsSub: id === 'voice' ? 'assistant' : id,
      }
    case 'plugins':
      return { view: 'settings', activeId: null, sub: 'chat', settingsSub: 'plugins' }
    case 'plugin-registry':
      return { view: 'settings', activeId: null, sub: 'chat', settingsSub: 'registry' }
    case 'plugin-settings':
      // Retired page: plugin settings now live inline on Settings → Plugins.
      return { view: 'settings', activeId: null, sub: 'chat', settingsSub: 'plugins' }
    case 'reports': {
      // `/reports` — index; `/reports/<folder>/<file>` — single report
      // viewer. We compose the same `<folder>/<file>` id the tab strip
      // uses so both surfaces share one identifier.
      const folder = segments[1]
      const file = segments[2]
      const activeId = folder && file ? `${folder}/${file}` : null
      return { view: 'reports', activeId, sub: 'chat' }
    }
    case 'plan':
      return { view: 'plan', activeId: id, sub: 'chat' }
    case 'review':
      // `/review` — the index; `/review/<id>` — one document review.
      return { view: 'docReview', activeId: id, sub: 'chat' }
    case 'terminals':
      // `/terminals` — the list; `/terminals/<id>` — one terminal's tab.
      return { view: 'terminals', activeId: id, sub: 'chat' }
    case 'users':
      // User management moved into Settings; the old URL keeps working.
      return { view: 'settings', activeId: null, sub: 'chat', settingsSub: 'users' }
    case 'plugin-page':
      return {
        view: 'pluginPage',
        activeId: id && third ? `${id}:${third}` : null,
        sub: 'chat',
      }
    default:
      return { view: 'sessions', activeId: null, sub: 'chat' }
  }
}

/** The card a project URL opens: `/projects/<pid>?card=<id>` (what link
 *  previews and shared links use) or `/projects/<pid>/cards/<id>`. */
function routeCardId(): string | null {
  const segments = window.location.pathname.split('/').filter(Boolean)
  if (segments[0] !== 'projects') return null
  if (segments[2] === 'cards' && segments[3]) return segments[3]
  return new URLSearchParams(window.location.search).get('card')
}

/** Build a URL path for a given view, optional ID, and optional sub-view. */
function buildPath(view: View, activeId?: string | null, sub?: SessionSub): string {
  if ((view === 'sessions' || view === 'projects') && activeId && sub === 'todos') {
    return `/${view}/${activeId}/todos`
  }
  if (
    (view === 'sessions' || view === 'projects' || view === 'folders') &&
    activeId &&
    sub &&
    sub.startsWith('plugin:')
  ) {
    return `/${view}/${activeId}/plugin/${sub.slice('plugin:'.length)}`
  }
  if (view === 'folders' && activeId && sub === 'repos') {
    return `/folders/${activeId}/repos`
  }
  if (view === 'folders' && activeId && sub === 'files') {
    return `/folders/${activeId}/files`
  }
  // A folder id alone is not a route — the Folders page shows the whole list.
  if (view === 'folders') return '/folders'
  if (view === 'docReview') {
    // The route segment is `review`; the View value is camelCase, so this
    // can't fall through to the generic `/${view}/...` branch below.
    return activeId ? `/review/${activeId}` : '/review'
  }
  if (view === 'repeatingTasks') {
    return activeId ? `/repeating-tasks/${activeId}` : '/repeating-tasks'
  }
  if (view === 'reports') {
    // activeId is the `<folder>/<file>` pair; do NOT encode the slash
    // (it's the path separator). Each segment is already restricted to
    // the safe charset by the reports route, so passing through is OK.
    return activeId ? `/reports/${activeId}` : '/reports'
  }
  if (view === 'pluginPage') {
    // activeId is the `plugin:itemId` composite; the colon becomes the
    // path separator.
    return activeId ? `/plugin-page/${activeId.replace(':', '/')}` : '/'
  }
  if (activeId) return `/${view}/${activeId}`
  if (view === 'sessions') return '/'
  return `/${view}`
}

function formatRelativeTime(dateStr: string): string {
  const now = Date.now()
  const then = new Date(dateStr).getTime()
  const diffMs = now - then
  if (diffMs < 0) return 'just now'
  const seconds = Math.floor(diffMs / 1000)
  if (seconds < 60) return 'just now'
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes}m ago`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours}h ago`
  const days = Math.floor(hours / 24)
  if (days === 1) return 'yesterday'
  if (days < 30) return `${days}d ago`
  const months = Math.floor(days / 30)
  return `${months}mo ago`
}

function App() {
  const initialized = useAuthStore((s) => s.initialized)
  const authenticated = useAuthStore((s) => s.authenticated)
  const user = useAuthStore((s) => s.user)
  const checkAuth = useAuthStore((s) => s.checkAuth)
  // First-run setup wizard gate: only an admin sees it, and only while the
  // server says setup is incomplete. `null` = not answered yet, so nothing
  // flashes before the fetch resolves; only the wizard's explicit Finish
  // (POST /api/settings/setup/complete) flips it for good.
  const [setupCompleted, setSetupCompleted] = useState<boolean | null>(null)
  // Where the wizard resumes: the password step's state and the furthest
  // step reached, both stored server-side so a reload never starts over.
  const [setupProgress, setSetupProgress] = useState<SetupProgress>({
    passwordChanged: false,
    step: 0,
  })
  useEffect(() => {
    if (!authenticated || user?.role !== 'admin') return
    let cancelled = false
    authedFetch('/api/settings/setup')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { completed?: boolean; password_changed?: boolean; step?: number } | null) => {
        if (cancelled || typeof data?.completed !== 'boolean') return
        setSetupProgress({
          passwordChanged: data.password_changed === true,
          step: typeof data.step === 'number' ? data.step : 0,
        })
        setSetupCompleted(data.completed)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [authenticated, user])
  const logout = useAuthStore((s) => s.logout)
  const connected = useUiStore((s) => s.connected)
  const connect = useWsStore((s) => s.connect)
  const disconnect = useWsStore((s) => s.disconnect)
  const sessions = useSessionsStore((s) => s.sessions)
  const sessionsLoaded = useSessionsStore((s) => s.sessionsLoaded)
  const sessionsNextCursor = useSessionsStore((s) => s.sessionsNextCursor)
  const sessionsLoadingMore = useSessionsStore((s) => s.sessionsLoadingMore)
  const fetchMoreSessions = useSessionsStore((s) => s.fetchMoreSessions)
  const activeSessionId = useSessionsStore((s) => s.activeSessionId)
  const fetchSessions = useSessionsStore((s) => s.fetchSessions)
  const setActiveSession = useSessionsStore((s) => s.setActiveSession)
  const deleteSession = useSessionsStore((s) => s.deleteSession)
  const keepSession = useSessionsStore((s) => s.keepSession)
  const renameSession = useSessionsStore((s) => s.renameSession)
  const setSessionAutoswitch = useSessionsStore((s) => s.setSessionAutoswitch)
  const clearSession = useSessionsStore((s) => s.clearSession)
  const terminateAgent = useSessionsStore((s) => s.terminateAgent)
  const fetchEvents = useSessionsStore((s) => s.fetchEvents)
  const processing = useSessionsStore((s) => s.processing)
  const markSessionRead = useSessionsStore((s) => s.markSessionRead)
  const unreadSessions = useSessionsStore((s) => s.unreadSessions)
  const sessionSearchResults = useSessionsStore((s) => s.sessionSearchResults)
  const sessionSearchNextCursor = useSessionsStore((s) => s.sessionSearchNextCursor)
  const sessionSearchLoading = useSessionsStore((s) => s.sessionSearchLoading)
  const setSessionSearchQuery = useSessionsStore((s) => s.setSessionSearchQuery)
  const fetchMoreSessionSearch = useSessionsStore((s) => s.fetchMoreSessionSearch)
  const projects = useProjectsStore((s) => s.projects)
  const projectsLoaded = useProjectsStore((s) => s.projectsLoaded)
  const activeProjectId = useProjectsStore((s) => s.activeProjectId)
  const deleteProject = useProjectsStore((s) => s.deleteProject)
  const updateProject = useProjectsStore((s) => s.updateProject)
  const fetchProjects = useProjectsStore((s) => s.fetchProjects)
  const folders = useFoldersStore((s) => s.folders)
  const fetchFolders = useFoldersStore((s) => s.fetchFolders)

  const folderMap = useMemo(() => {
    const m = new Map<string, string>()
    for (const f of folders) m.set(f.id, f.name)
    return m
  }, [folders])

  // Lookup tables used by the tab strip to resolve a tab's live name
  // (a rename mid-session shows up on the chip instantly, without
  // waiting on the next /api/me/tabs refetch). Kept up here so the
  // TabBar's registry handlers can close over them without paying
  // for a fresh `new Map(...)` per row.
  const sessionMap = useMemo(() => new Map(sessions.map((s) => [s.id, s])), [sessions])
  const sessionAutoswitchOn = (id: string) => {
    const s = sessionMap.get(id)
    return s?.model_autoswitch ?? !!s?.is_worker
  }
  const projectMap = useMemo(() => new Map(projects.map((p) => [p.id, p])), [projects])

  // Defense-in-depth: experts must never appear in the chat session
  // list. The API (GET /api/sessions) already excludes them, but filter
  // again client-side so a backend regression can't leak them here.
  const chatSessions = useMemo(() => sessions.filter((s) => !s.is_expert), [sessions])

  const setActiveProject = useProjectsStore((s) => s.setActiveProject)

  // Parse initial route
  const initialRoute = useMemo(() => parseRoute(), [])
  const [view, setViewRaw] = useState<View>(initialRoute.view)
  const [sessionSub, setSessionSub] = useState<SessionSub>(initialRoute.sub)
  const [activeRepeatingTaskId, setActiveRepeatingTaskId] = useState<string | null>(
    initialRoute.view === 'repeatingTasks' ? initialRoute.activeId : null,
  )
  // Folder whose plugin page is open (`/folders/<id>/plugin/<itemId>`); null
  // on the plain folder list.
  const [activeFolderId, setActiveFolderId] = useState<string | null>(
    initialRoute.view === 'folders' ? initialRoute.activeId : null,
  )
  // Active report — encoded `<folder>/<file>` pair when the route is
  // `/reports/:folder/:file`, null on the `/reports` index. Kept as a
  // single string (not split into two `useState`s) so the registry can
  // pass it straight to the tab strip as `item_id` and so the storage
  // shape matches what the backend persists in `user_tabs.item_id`.
  const initialReportId =
    initialRoute.view === 'reports' && initialRoute.activeId ? initialRoute.activeId : null
  const [activeReportId, setActiveReportId] = useState<string | null>(initialReportId)
  const repeatingTasks = useRepeatingTasksStore((s) => s.tasks)
  const [showNewSession, setShowNewSession] = useState(false)
  const [showNewView, setShowNewView] = useState(false)
  const [showShortcuts, setShowShortcuts] = useState(false)
  const [showNewProject, setShowNewProject] = useState(false)
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null)
  const [selectedSessions, setSelectedSessions] = useState<Set<string>>(() => new Set())
  const [confirmBulkDelete, setConfirmBulkDelete] = useState(false)
  const [bulkDeleteBusy, setBulkDeleteBusy] = useState(false)
  const [bulkDeleteError, setBulkDeleteError] = useState<string | null>(null)
  const [sessionFilterInput, setSessionFilterInput] = useState('')
  const sessionSearchActive = sessionFilterInput.trim() !== ''
  const chatSessionSearchResults = useMemo(
    () => (sessionSearchResults ?? []).filter((s) => !s.is_expert),
    [sessionSearchResults],
  )
  const [confirmDeleteProjectId, setConfirmDeleteProjectId] = useState<string | null>(null)
  const [confirmClearSessionId, setConfirmClearSessionId] = useState<string | null>(null)
  const [confirmTerminateSessionId, setConfirmTerminateSessionId] = useState<string | null>(null)
  const [memorySessionId, setMemorySessionId] = useState<string | null>(null)
  const [skillsSessionId, setSkillsSessionId] = useState<string | null>(null)
  const [confirmDeleteRepeatingTaskId, setConfirmDeleteRepeatingTaskId] = useState<string | null>(
    null,
  )
  const [renameTarget, setRenameTarget] = useState<{ type: TabType; id: string } | null>(null)
  const [announcement, setAnnouncement] = useState<Announcement | null>(null)
  const [userMenuOpen, setUserMenuOpen] = useState(false)
  const [showChangePassword, setShowChangePassword] = useState(false)
  // Which Settings sub-page to open on mount, parsed from the URL
  // (`/settings/<sub>` or a legacy deep link like `/plugins`); null lands
  // on the default page. SettingsPage validates unknown ids.
  const [settingsSub, setSettingsSub] = useState<string | null>(initialRoute.settingsSub ?? null)
  // The notice after an agent navigated this tab (`ui-navigate`): what was
  // opened, by whom, and the URL to go Back to.
  const [agentNav, setAgentNav] = useState<{ key: number; message: string; from: string } | null>(
    null,
  )
  // Plugin-contributed user-menu links (generic; populated from /api/plugins).
  const [uiPanels, setUiPanels] = useState<UiPanel[]>([])
  // Plugin-contributed left-rail entries (generic; same /api/plugins catalog).
  const [sidebarItems, setSidebarItems] = useState<SidebarItem[]>([])
  // False until /api/plugins answers. A deep link to a plugin page must not
  // flash "no longer available" while the catalog is still in flight.
  const [pluginsLoaded, setPluginsLoaded] = useState(false)
  // `plugin:itemId` composite of the open plugin full page (rail entries
  // below Sessions). Lazily seeded from the URL so a bookmarked
  // /plugin-page/<plugin>/<item> reload lands back on the page.
  const [activePluginPageId, setActivePluginPageId] = useState<string | null>(() => {
    const r = parseRoute()
    return r.view === 'pluginPage' ? r.activeId : null
  })
  // Query string (no leading `?`) the open plugin page was deep-linked with —
  // seeded from the URL so a bookmark keeps it, replaced when one plugin page
  // hands off to another, and cleared by a plain rail click.
  const [pluginPageQuery, setPluginPageQuery] = useState<string>(() =>
    parseRoute().view === 'pluginPage' ? window.location.search.replace(/^\?/, '') : '',
  )
  // Id of the plan open in the full-page viewer. Held in state (not read
  // from parseRoute() during render) so back/forward between two plans
  // actually re-renders: the view stays 'plan', so only this changing can
  // tell React the page is different.
  const [activePlanId, setActivePlanId] = useState<string | null>(
    initialRoute.view === 'plan' ? initialRoute.activeId : null,
  )
  // Id of the document review open in the full-page screen — null on the
  // `/review` index. Same reason as `activePlanId` for holding it in state.
  const [activeReviewId, setActiveReviewId] = useState<string | null>(
    initialRoute.view === 'docReview' ? initialRoute.activeId : null,
  )
  // Terminal shown at `/terminals/<id>`; null on the Terminals list.
  const [activeTerminalId, setActiveTerminalId] = useState<string | null>(
    initialRoute.view === 'terminals' ? initialRoute.activeId : null,
  )
  const [showNewTerminal, setShowNewTerminal] = useState(false)
  const [renameTerminalId, setRenameTerminalId] = useState<string | null>(null)
  const [confirmCloseTerminalId, setConfirmCloseTerminalId] = useState<string | null>(null)
  const [addToViewTerminalId, setAddToViewTerminalId] = useState<string | null>(null)
  const terminals = useTerminalsStore((s) => s.terminals)
  const openTabs = useTabsStore((s) => s.tabs)
  // Saved multi-session view open at `/views/<id>`; null on the list.
  const [activeViewId, setActiveViewId] = useState<string | null>(
    initialRoute.view === 'views' ? initialRoute.activeId : null,
  )
  // Plugin-contributed full-page entries for the project / session pages, and
  // for a Folders page row (scoped to that folder).
  const [projectItems, setProjectItems] = useState<SidebarItem[]>([])
  const [sessionItems, setSessionItems] = useState<SidebarItem[]>([])
  const [folderItems, setFolderItems] = useState<SidebarItem[]>([])
  const [openPanel, setOpenPanel] = useState<UiPanel | null>(null)
  const userMenuRef = useRef<HTMLDivElement | null>(null)
  // Anchor for the portaled user-menu dropdown when the rail is the
  // desktop left sidebar: captured from the avatar's rect at open time.
  // The top-bar (mobile) layout anchors purely in CSS (see mobile.css).
  // State, not a ref: the popup reads it during render, and reading a ref
  // there is both a lint error and a stale-value hazard.
  const [userMenuAnchor, setUserMenuAnchor] = useState<{ left: number; bottom: number } | null>(
    null,
  )
  const railIsTopbar = useMediaQuery('(max-width: 768px)')

  // Load the plugin UI-panel catalog once authenticated so each declared
  // panel can appear as a link in the user dropdown menu. Refetch on
  // `peckboard:plugin-approval` so a just-approved plugin's folder/sidebar
  // items show up without a full reload (Project Planner after approve).
  useEffect(() => {
    // Only fetch when authenticated. When logged out the user menu isn't
    // rendered, so stale panels can't show; the next login refetches.
    if (!authenticated) return
    let cancelled = false
    const loadCatalog = () => {
      authedFetch('/api/plugins')
        .then((res) => (res.ok ? res.json() : Promise.reject(new Error(`HTTP ${res.status}`))))
        .then(
          (data: {
            ui_panels?: UiPanel[]
            sidebar_items?: SidebarItem[]
            project_items?: SidebarItem[]
            session_items?: SidebarItem[]
            folder_items?: SidebarItem[]
          }) => {
            if (cancelled) return
            setUiPanels(data.ui_panels ?? [])
            setSidebarItems(data.sidebar_items ?? [])
            setProjectItems(data.project_items ?? [])
            setSessionItems(data.session_items ?? [])
            setFolderItems(data.folder_items ?? [])
            setPluginsLoaded(true)
          },
        )
        .catch(() => {
          if (!cancelled) {
            setUiPanels([])
            setSidebarItems([])
            setProjectItems([])
            setSessionItems([])
            setFolderItems([])
            setPluginsLoaded(true)
          }
        })
    }
    loadCatalog()
    window.addEventListener('peckboard:plugin-approval', loadCatalog)
    return () => {
      cancelled = true
      window.removeEventListener('peckboard:plugin-approval', loadCatalog)
    }
  }, [authenticated])

  useEffect(() => {
    if (!userMenuOpen) return
    const onClick = (e: MouseEvent) => {
      // The dropdown is portaled to <body>, so it is not inside
      // userMenuRef — clicks within it must not count as outside.
      const target = e.target as HTMLElement | null
      if (target?.closest('.user-menu-dropdown')) return
      if (userMenuRef.current && !userMenuRef.current.contains(e.target as Node)) {
        setUserMenuOpen(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setUserMenuOpen(false)
    }
    document.addEventListener('mousedown', onClick)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onClick)
      document.removeEventListener('keydown', onKey)
    }
  }, [userMenuOpen])

  // Navigate: update view + push URL
  const navigate = useCallback(
    (newView: View, activeId?: string | null, sub: SessionSub = 'chat') => {
      setViewRaw(newView)
      setSessionSub(sub)
      const path = buildPath(newView, activeId, sub)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    },
    [],
  )
  // The voice conversation outlives the Assistant page (leaving it keeps
  // talking, in the compact panel); it ends on sign-out or app unmount.
  useEffect(() => {
    if (!authenticated) return
    return () => useVoiceStore.getState().closePanel()
  }, [authenticated])

  // Terminals: load the list once signed in, and let a plugin page (SSH
  // Fleet's per-host "Terminal" button) open a shell on one of its hosts —
  // created here, shown as a tab straight away.
  useEffect(() => {
    if (!authenticated) return
    void useTerminalsStore.getState().fetchTerminals()
    const onOpenTerminal = (e: Event) => {
      const detail = (e as CustomEvent<{ plugin_id: string; host_id: string }>).detail
      if (!detail) return
      useTerminalsStore
        .getState()
        .create(detail.plugin_id, detail.host_id)
        .then((t) => {
          setActiveTerminalId(t.id)
          navigate('terminals', t.id)
          void useTabsStore.getState().openTab('terminal', t.id)
        })
        .catch(() => {})
    }
    window.addEventListener('peckboard:open-terminal', onOpenTerminal)
    return () => window.removeEventListener('peckboard:open-terminal', onOpenTerminal)
  }, [authenticated, navigate])
  // Sync active IDs from initial URL once authenticated
  useEffect(() => {
    if (authenticated && initialRoute.activeId) {
      if (initialRoute.view === 'sessions') {
        setActiveSession(initialRoute.activeId)
      } else if (initialRoute.view === 'projects') {
        setActiveProject(initialRoute.activeId)
        const cardId = routeCardId()
        if (cardId) useVoiceNavStore.getState().requestCard(initialRoute.activeId, cardId)
      }
    }
  }, [authenticated, initialRoute, setActiveSession, setActiveProject])

  // Listen for popstate (back/forward)
  useEffect(() => {
    const onPopState = () => {
      const route = parseRoute()
      setViewRaw(route.view)
      setSessionSub(route.sub)
      setSettingsSub(route.settingsSub ?? null)
      if (route.view === 'sessions') {
        setActiveSession(route.activeId)
      } else if (route.view === 'projects') {
        setActiveProject(route.activeId)
        const cardId = routeCardId()
        if (route.activeId && cardId)
          useVoiceNavStore.getState().requestCard(route.activeId, cardId)
      } else if (route.view === 'repeatingTasks') {
        setActiveRepeatingTaskId(route.activeId)
      } else if (route.view === 'reports') {
        setActiveReportId(route.activeId)
      } else if (route.view === 'folders') {
        setActiveFolderId(route.activeId)
      } else if (route.view === 'pluginPage') {
        setActivePluginPageId(route.activeId)
        // Back/forward must restore the deep-link query too, not just the page.
        setPluginPageQuery(window.location.search.replace(/^\?/, ''))
      } else if (route.view === 'plan') {
        setActivePlanId(route.activeId)
      } else if (route.view === 'docReview') {
        setActiveReviewId(route.activeId)
      } else if (route.view === 'terminals') {
        setActiveTerminalId(route.activeId)
      } else if (route.view === 'views') {
        setActiveViewId(route.activeId)
      }
    }
    window.addEventListener('popstate', onPopState)
    return () => window.removeEventListener('popstate', onPopState)
  }, [setActiveSession, setActiveProject])

  // Global keyboard shortcuts (Cmd/Ctrl+1..9 tab switching lives in
  // TabBar, which owns the tab-kind registry). Modifier combos fire
  // anywhere (matching Slack/Linear, Cmd/Ctrl+K works mid-typing); bare
  // keys (`n`, `?`) only fire outside text inputs and while no dialog is
  // open. Nothing here touches combos users rely on from the browser
  // (Cmd/Ctrl+W/T/L…) — and Cmd/Ctrl+N is browser-reserved and never
  // reaches the page, which is why New Session is the bare `n`.
  // Cmd/Ctrl+F is handled by ChatView (transcript search) when a chat is
  // open.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Keys typed into a terminal belong to the remote shell (Ctrl+K is
      // readline kill-line there), never to app shortcuts.
      if ((e.target as HTMLElement | null)?.closest?.('.terminal-pane')) return
      const mod = e.metaKey || e.ctrlKey
      if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') {
        e.preventDefault()
        setActiveSession(null)
        navigate('sessions', null)
        // The search box mounts with the list view; focus it once rendered.
        requestAnimationFrame(() => {
          document.querySelector<HTMLInputElement>('[data-testid="session-filter"]')?.focus()
        })
        return
      }
      if (mod || e.altKey) return
      const t = e.target as HTMLElement | null
      if (
        t &&
        (t.tagName === 'INPUT' ||
          t.tagName === 'TEXTAREA' ||
          t.tagName === 'SELECT' ||
          t.isContentEditable)
      ) {
        return
      }
      // Modals portal onto body as `.modal-backdrop`; bare keys must not
      // fire underneath one (e.g. `n` while a confirm dialog is up).
      if (document.querySelector('.modal-backdrop')) return
      if (e.key === '?') {
        e.preventDefault()
        setShowShortcuts(true)
        return
      }
      if (e.key === 'n') {
        e.preventDefault()
        setShowNewSession(true)
        return
      }
      if (e.key === 't') {
        e.preventDefault()
        setShowNewTerminal(true)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [navigate, setActiveSession])

  // When activeSessionId changes, update URL.
  useEffect(() => {
    if (view === 'sessions') {
      const path = buildPath('sessions', activeSessionId, activeSessionId ? sessionSub : 'chat')
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeSessionId, sessionSub])

  // When activeProjectId changes, update URL.
  useEffect(() => {
    if (view === 'projects') {
      const path = buildPath('projects', activeProjectId, activeProjectId ? sessionSub : 'chat')
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeProjectId, sessionSub])

  // When the active repeating task changes, update URL.
  useEffect(() => {
    if (view === 'repeatingTasks') {
      const path = buildPath('repeatingTasks', activeRepeatingTaskId)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeRepeatingTaskId])

  // When the active report changes, update URL.
  useEffect(() => {
    if (view === 'reports') {
      const path = buildPath('reports', activeReportId)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeReportId])

  // When the active saved view changes, update URL.
  useEffect(() => {
    if (view === 'views') {
      const path = buildPath('views', activeViewId)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeViewId])
  // When the active document review changes, update URL.
  useEffect(() => {
    if (view === 'docReview') {
      const path = buildPath('docReview', activeReviewId)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeReviewId])
  // When the active terminal changes, update URL.
  useEffect(() => {
    if (view === 'terminals') {
      const path = buildPath('terminals', activeTerminalId)
      if (window.location.pathname !== path) {
        history.pushState(null, '', path)
      }
    }
  }, [view, activeTerminalId])
  // A terminal shown by URL (reload, bookmark, link) gets its tab, like a
  // session does. Idempotent for one that already has one.
  useEffect(() => {
    if (authenticated && view === 'terminals' && activeTerminalId) {
      void useTabsStore.getState().openTab('terminal', activeTerminalId)
    }
  }, [authenticated, view, activeTerminalId])

  // Track the on-screen keyboard via `visualViewport` and shrink the app
  // to the visible region so the top of the UI doesn't scroll off when
  // an input is focused. Plain `100dvh` doesn't reliably react to the
  // keyboard on iOS Safari.
  //
  // iPad gotcha: in Stage Manager / Split View, the *system* keyboard
  // belongs to another app while our `visualViewport.height` still
  // reports the shrunk size. We must only apply the shrink when *we*
  // own the keyboard — gated on `document.hasFocus()` AND an editable
  // element being focused inside our document. Otherwise leave height
  // at `window.innerHeight`.
  useEffect(() => {
    const root = document.documentElement
    const vv = window.visualViewport

    const isEditableFocused = (): boolean => {
      const el = document.activeElement as HTMLElement | null
      if (!el || el === document.body) return false
      const tag = el.tagName
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true
      return el.isContentEditable
    }

    // Only gate the shrink on Stage-Manager-capable widths (iPad-sized).
    // On phones, document.hasFocus() can transiently return false while
    // the keyboard animates open — which then unshrinks the layout and
    // strands the input bar behind the keyboard. Phones don't have
    // Stage Manager, so the isEditableFocused() check below is enough.
    const isTablet = () => window.matchMedia('(min-width: 768px)').matches

    // Last values written, so the many events below (iOS fires a
    // visualViewport scroll for every reveal / loupe / bar tweak) don't
    // rewrite the root custom property — and restyle the whole document
    // — when nothing changed.
    let lastHeight = ''
    let lastKeyboardOpen = false

    const update = () => {
      let height = `${window.innerHeight}px`
      let keyboardOpen = false
      const focusOwned = isTablet()
        ? document.hasFocus() && isEditableFocused()
        : isEditableFocused()
      if (vv && focusOwned) {
        const delta = window.innerHeight - vv.height
        // Threshold filters out non-keyboard chrome shifts (e.g. iOS
        // URL bar) which we want `100dvh` semantics for, not a hard
        // pixel pin. 50px is below the smallest realistic soft keyboard
        // (typical iOS/Android keyboards are 240px+) but above the
        // ~30-40px URL-bar collapse on iOS Safari.
        if (delta > 50) {
          height = `${vv.height}px`
          keyboardOpen = true
        }
      }
      if (height !== lastHeight) {
        root.style.setProperty('--app-height', height)
        lastHeight = height
      }
      // `html[data-keyboard-open]` top-anchors modals (auth.css). A
      // centred modal moved by half of every keyboard-height change —
      // the iOS QuickType / one-time-code AutoFill bar coming and going
      // — so the login 2FA field slid under the user's finger and iOS
      // dropped its Paste callout.
      if (keyboardOpen !== lastKeyboardOpen) {
        root.toggleAttribute('data-keyboard-open', keyboardOpen)
        lastKeyboardOpen = keyboardOpen
      }
      // iOS Safari auto-scrolls the *layout* viewport so a focused
      // input near the bottom stays in view above the keyboard. With
      // our `html { overflow: hidden }` setup that scroll has nowhere
      // to go on the document, but the window itself can still end up
      // at a non-zero scrollY — which on mobile renders as "the page
      // scrolled all the way down" with the top toolbar pushed
      // off-screen. Pin it back to (0,0) whenever an editable element
      // is focused — this catches both the immediate focusin scroll
      // and the second-tick visualViewport scroll that iOS does once
      // the keyboard has fully opened.
      if (isEditableFocused() && (window.scrollX !== 0 || window.scrollY !== 0)) {
        window.scrollTo(0, 0)
      }
    }

    // iOS keeps trying to scroll the window after a focus even after we
    // pin once in `update()` — typically a single follow-up tick. Keep
    // forcing scroll back to (0,0) while an editable element is focused.
    const pinScrollIfFocused = () => {
      if (!isEditableFocused()) return
      if (window.scrollX !== 0 || window.scrollY !== 0) {
        window.scrollTo(0, 0)
      }
    }

    update()
    vv?.addEventListener('resize', update)
    vv?.addEventListener('scroll', update)
    window.addEventListener('resize', update)
    window.addEventListener('focus', update)
    window.addEventListener('blur', update)
    window.addEventListener('scroll', pinScrollIfFocused, { passive: true })
    document.addEventListener('focusin', update)
    document.addEventListener('focusout', update)
    document.addEventListener('visibilitychange', update)

    return () => {
      vv?.removeEventListener('resize', update)
      vv?.removeEventListener('scroll', update)
      window.removeEventListener('resize', update)
      window.removeEventListener('focus', update)
      window.removeEventListener('blur', update)
      window.removeEventListener('scroll', pinScrollIfFocused)
      document.removeEventListener('focusin', update)
      document.removeEventListener('focusout', update)
      document.removeEventListener('visibilitychange', update)
      root.removeAttribute('data-keyboard-open')
    }
  }, [])

  useEffect(() => {
    checkAuth()
  }, [checkAuth])

  useEffect(() => {
    if (authenticated) {
      connect()
      fetchSessions()
      // Projects list is needed at startup (not just when ProjectList
      // mounts) so the tab strip can validate project tabs against it
      // — otherwise it can't tell an orphan project tab from a
      // not-yet-loaded one and either leaks phantom chips or wrongly
      // closes a real tab.
      fetchProjects()
      fetchFolders()
      useTabsStore.getState().fetchTabs()
      const stopTabsSync = startTabsAutoSync()
      // Fetch announcements
      authedFetch('/api/announcements')
        .then((res) => (res.ok ? res.json() : []))
        .then((data: Announcement[]) => {
          if (Array.isArray(data) && data.length > 0) {
            setAnnouncement(data[0])
          }
        })
        .catch(() => {})
      return () => {
        disconnect()
        stopTabsSync()
      }
    }
  }, [authenticated, connect, disconnect, fetchSessions, fetchProjects, fetchFolders])

  // The WS store dispatches this event for both 'created' and 'dismissed'
  // announcement broadcasts (ws.ts) — without a listener here, live
  // announcements only showed up after a manual reload.
  useEffect(() => {
    const onAnnouncement = (e: Event) => {
      const frame = (e as CustomEvent).detail as { data?: Record<string, unknown> }
      const msg = (frame.data ?? {}) as {
        action?: string
        id?: string
        title?: string
        message?: string
      }
      if (msg.action === 'created' && msg.id) {
        setAnnouncement({
          id: msg.id,
          kind: 'info',
          title: msg.title ?? '',
          message: msg.message ?? '',
          detail: null,
          created_at: new Date().toISOString(),
        })
      } else if (msg.action === 'dismissed') {
        setAnnouncement((prev) => (prev && prev.id === msg.id ? null : prev))
      }
    }
    window.addEventListener('peckboard:announcement', onAnnouncement)
    return () => window.removeEventListener('peckboard:announcement', onAnnouncement)
  }, [])

  // Debounce the sessions-sidebar search box: fire the server query
  // ~250ms after the user stops typing rather than on every keystroke,
  // since each query is a paginated network round trip.
  useEffect(() => {
    const handle = setTimeout(() => {
      void setSessionSearchQuery(sessionFilterInput)
    }, 250)
    return () => clearTimeout(handle)
  }, [sessionFilterInput, setSessionSearchQuery])

  // Open / promote a tab whenever the user activates a session or
  // project — this is what makes "MRU + cross-device sync" Just Work,
  // because every navigation goes through these state changes (whether
  // it came from a tab click, the rail, a URL load, or back/forward).
  //
  // Two guards:
  //
  // 1. The store must be loaded and the item must exist. Without that,
  //    a stale URL like `/sessions/<deleted-id>` (a bookmark, browser
  //    history, or another device that just deleted the session) would
  //    write a phantom `user_tabs` row that the strip then renders as
  //    a chip labelled "Session". If the id is unknown after loading,
  //    clear the active id so the URL drops back to the list view.
  //
  // 2. Store the tab only on an activation EDGE (the active id
  //    changing), tracked in lastOpenedSessionTab / lastOpenedProjectTab.
  //    The effects also re-run whenever the sessions/projects arrays
  //    refetch; without the edge guard, a window still sitting on the
  //    item silently re-inserted a tab the user had just closed (here
  //    or on another device) on the next poll. A closed tab must stay
  //    closed until the user deliberately activates the item again —
  //    every activation path (rail → list → click, tab chip, URL load,
  //    back/forward) passes through a null or different active id
  //    first, which re-arms the edge below.
  const lastOpenedSessionTab = useRef<string | null>(null)
  useEffect(() => {
    if (!authenticated) return
    if (!activeSessionId) {
      // Deactivation (including closing the active tab) re-arms the
      // edge: re-selecting the same item later stores its tab again.
      lastOpenedSessionTab.current = null
      return
    }
    if (!sessionsLoaded) return
    if (lastOpenedSessionTab.current === activeSessionId) return
    if (sessions.some((s) => s.id === activeSessionId)) {
      lastOpenedSessionTab.current = activeSessionId
      useTabsStore.getState().openTab('session', activeSessionId)
      return
    }
    // Not in the plain-sessions list. Worker sessions are excluded from
    // GET /api/sessions on purpose (they'd clutter the user's session
    // list), but a card's "View Session" link points straight at the
    // worker's id — so we must verify the session exists rather than
    // assume "not in list = deleted" and drop activeSessionId.
    let cancelled = false
    authedFetch(`/api/sessions/${activeSessionId}`)
      .then((res) => {
        if (cancelled) return
        if (res.ok) {
          lastOpenedSessionTab.current = activeSessionId
          useTabsStore.getState().openTab('session', activeSessionId)
        } else {
          setActiveSession(null)
        }
      })
      .catch(() => {
        if (!cancelled) setActiveSession(null)
      })
    return () => {
      cancelled = true
    }
  }, [authenticated, activeSessionId, sessionsLoaded, sessions, setActiveSession])

  // Open a session tab on demand — used by the "Install in a session" flow
  // (utils/installSession) after it creates a temp session, and safe for any
  // future caller that wants to focus a freshly-created session.
  useEffect(() => {
    if (!authenticated) return
    const onOpenSession = (e: Event) => {
      const id = (e as CustomEvent).detail?.session_id as string | undefined
      if (!id) return
      void fetchSessions()
      setActiveSession(id)
      navigate('sessions', id)
      useTabsStore.getState().openTab('session', id)
    }
    window.addEventListener('peckboard:open-session', onOpenSession)
    return () => window.removeEventListener('peckboard:open-session', onOpenSession)
  }, [authenticated, fetchSessions, setActiveSession, navigate])

  // One plugin page handing off to another, optionally with a query —
  // graphify's "Install from App Manager" button (PluginFullPage validates
  // the message). This is a navigation, not a popup: a `target=_blank` tab
  // opened from a plugin iframe inherits its sandbox, and the opaque origin
  // that results gets the app's own assets 403'd by `origin_check`.
  useEffect(() => {
    if (!authenticated) return
    const onOpenPluginPage = (e: Event) => {
      const d = (e as CustomEvent).detail as {
        plugin?: string
        item?: string
        query?: string
      }
      if (!d?.plugin || !d?.item) return
      const query = d.query ?? ''
      setActivePluginPageId(`${d.plugin}:${d.item}`)
      setPluginPageQuery(query)
      navigate('pluginPage', `${d.plugin}:${d.item}`)
      // navigate() builds a path without a query; put the deep link back on
      // the URL so a reload or a copied link lands on the same request.
      const path = `/plugin-page/${d.plugin}/${d.item}${query ? `?${query}` : ''}`
      if (window.location.pathname + window.location.search !== path) {
        history.replaceState(null, '', path)
      }
    }
    window.addEventListener('peckboard:open-plugin-page', onOpenPluginPage)
    return () => window.removeEventListener('peckboard:open-plugin-page', onOpenPluginPage)
  }, [authenticated, navigate])

  // An agent opened something on the user's screen: `ui_open`, the voice
  // assistant's `show_view`, or a view tool's `show` (ids already resolved
  // server-side, and the server already picked this tab as the one that
  // follows; see voice/navigation.ts and `UserAudience::Foreground`).
  useEffect(() => {
    if (!authenticated) return
    const onUiNavigate = (e: Event) => {
      const parsed = parseUiNavigate((e as CustomEvent).detail)
      if (!parsed) return
      const t = parsed.nav
      const from = window.location.pathname + window.location.search
      if (t.target === 'session') {
        window.dispatchEvent(
          new CustomEvent('peckboard:open-session', { detail: { session_id: t.id } }),
        )
      } else if (t.target === 'project' || t.target === 'card') {
        const projectId = t.target === 'card' ? t.projectId : t.id
        if (t.target === 'card') useVoiceNavStore.getState().requestCard(projectId, t.id)
        const open = () => {
          setActiveProject(projectId)
          navigate('projects', projectId)
        }
        // A project created after the list loaded would be cleared as
        // unknown by the active-project effect — refetch first.
        const { projects, fetchProjects } = useProjectsStore.getState()
        if (projects.some((p) => p.id === projectId)) open()
        else void fetchProjects().then(open)
      } else if (t.target === 'folder') {
        setActiveFolderId(t.id)
        navigate('folders', t.id, 'repos')
      } else if (t.target === 'view') {
        setActiveViewId(t.id)
        navigate('views', t.id)
      } else if (t.target === 'settings') {
        setSettingsSub(t.sub)
        navigate('settings', t.sub)
      } else if (t.target === 'plugin_page') {
        window.dispatchEvent(
          new CustomEvent('peckboard:open-plugin-page', {
            detail: { plugin: t.plugin, item: t.item, query: t.query },
          }),
        )
      } else {
        const target = UI_PAGE_VIEWS[t.page]
        if (target === 'sessions') setActiveSession(null)
        if (target === 'projects') setActiveProject(null)
        if (target === 'views') setActiveViewId(null)
        if (target === 'settings') setSettingsSub(null)
        navigate(target, null)
      }
      setAgentNav((prev) => ({
        key: (prev?.key ?? 0) + 1,
        message: `${parsed.sourceName} opened ${parsed.label}`,
        from,
      }))
    }
    window.addEventListener('peckboard:ui-navigate', onUiNavigate)
    return () => window.removeEventListener('peckboard:ui-navigate', onUiNavigate)
  }, [authenticated, navigate, setActiveSession, setActiveProject])
  const dismissAgentNav = useCallback(() => setAgentNav(null), [])
  // Back: undo the agent's jump (popstate restores the previous route) —
  // only when it actually pushed a new URL.
  const agentNavBack = () => {
    const from = agentNav?.from
    setAgentNav(null)
    if (from !== undefined && window.location.pathname + window.location.search !== from) {
      history.back()
    }
  }
  const lastOpenedProjectTab = useRef<string | null>(null)
  useEffect(() => {
    if (!authenticated) return
    if (!activeProjectId) {
      lastOpenedProjectTab.current = null
      return
    }
    if (!projectsLoaded) return
    if (projects.some((p) => p.id === activeProjectId)) {
      if (lastOpenedProjectTab.current !== activeProjectId) {
        lastOpenedProjectTab.current = activeProjectId
        useTabsStore.getState().openTab('project', activeProjectId)
      }
    } else {
      setActiveProject(null)
    }
  }, [authenticated, activeProjectId, projectsLoaded, projects, setActiveProject])

  // Open / promote a tab for an active repeating task. The store
  // refuses to upsert a tab for a non-existent task (server-side 404
  // rolls back the optimistic insert), so even a stale URL can't write
  // a phantom row — we just open the tab and let the GET filter clean
  // up if something raced.
  useEffect(() => {
    if (!authenticated || !activeRepeatingTaskId) return
    useTabsStore.getState().openTab('repeating_task', activeRepeatingTaskId)
  }, [authenticated, activeRepeatingTaskId])

  // Open / promote a tab for an active report. Reports are file-backed
  // and the backend validates existence at upsert time; a stale URL
  // results in a 404 here, which closes the optimistic insert
  // gracefully without leaving a phantom chip.
  useEffect(() => {
    if (!authenticated || !activeReportId) return
    useTabsStore.getState().openTab('report', activeReportId)
  }, [authenticated, activeReportId])

  // When a repeating task is deleted (locally or cross-device), the
  // store cascade pulls the chip from the strip; the RepeatingTasksView
  // itself renders a "Task not found" empty-state on a stale id, so
  // there's no setState-in-effect cleanup to do here. The activeId
  // clears when the user clicks "Back to list".

  if (!initialized) {
    return (
      <div className="loading-screen">
        <img src="/favicon.svg" alt="Peckboard" width="64" height="64" />
        <span className="loading-text">Peckboard</span>
      </div>
    )
  }

  if (!authenticated) return <LoginModal />

  const dismissAnnouncement = async () => {
    if (!announcement) return
    const id = announcement.id
    setAnnouncement(null)
    try {
      await authedFetch(`/api/announcements/${id}`, { method: 'DELETE' })
    } catch {
      /* ignore */
    }
  }

  const toggleSessionSelected = (id: string) => {
    setSelectedSessions((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const confirmDelete = async () => {
    if (!confirmDeleteId) return
    try {
      await deleteSession(confirmDeleteId)
    } catch {
      /* ignore */
    }
    setConfirmDeleteId(null)
  }

  // Delete every selected session. Failures stay selected and the dialog
  // stays open naming them, so a partial failure never reads as success.
  const confirmBulkDeleteSessions = async () => {
    const ids = [...selectedSessions]
    setBulkDeleteBusy(true)
    setBulkDeleteError(null)
    const results = await Promise.allSettled(ids.map((id) => deleteSession(id)))
    setBulkDeleteBusy(false)
    const failed = ids.filter((_, i) => results[i].status === 'rejected')
    if (failed.length === 0) {
      setSelectedSessions(new Set())
      setConfirmBulkDelete(false)
      return
    }
    const first = results.find((r) => r.status === 'rejected') as PromiseRejectedResult
    const why = first.reason instanceof Error ? first.reason.message : String(first.reason)
    setSelectedSessions(new Set(failed))
    setBulkDeleteError(
      `Couldn't delete ${failed.length} of ${ids.length} sessions: ${why}. They're still selected.`,
    )
  }

  const confirmDeleteProject = async () => {
    if (!confirmDeleteProjectId) return
    try {
      await deleteProject(confirmDeleteProjectId)
    } catch {
      /* ignore */
    }
    setConfirmDeleteProjectId(null)
  }

  const confirmClearSession = async () => {
    if (!confirmClearSessionId) return
    const id = confirmClearSessionId
    setConfirmClearSessionId(null)
    try {
      await clearSession(id)
      // Refetch so the open ChatView (if any) reflects the empty event
      // list immediately — clearSession only wipes our local cache for
      // the cleared session, but the view subscribes by id and won't
      // notice an in-place mutation.
      await fetchEvents(id)
    } catch {
      /* ignore */
    }
  }

  const confirmTerminateSession = async () => {
    if (!confirmTerminateSessionId) return
    const id = confirmTerminateSessionId
    setConfirmTerminateSessionId(null)
    try {
      await terminateAgent(id)
    } catch {
      /* ignore */
    }
  }

  // The rename dialog is one shared modal; the tab kind decides its
  // wording and which store call it commits through.
  const handleRenameItem = (type: TabType, id: string) => {
    // Reports are file-backed and named at write time; no rename path.
    if (type === 'session' || type === 'project' || type === 'repeating_task') {
      setRenameTarget({ type, id })
    }
  }

  const renameSpec = (() => {
    if (!renameTarget) return null
    const { type, id } = renameTarget
    if (type === 'session') {
      return {
        title: 'Rename session',
        label: 'Session name',
        current: sessions.find((s) => s.id === id)?.name ?? '',
        submit: (name: string) => renameSession(id, name),
      }
    }
    if (type === 'project') {
      return {
        title: 'Rename project',
        label: 'Project name',
        current: projects.find((p) => p.id === id)?.name ?? '',
        submit: async (name: string) => {
          await updateProject(id, { name })
        },
      }
    }
    return {
      title: 'Rename repeating task',
      label: 'Task name',
      current: repeatingTasks.find((t) => t.id === id)?.name ?? '',
      submit: async (name: string) => {
        await useRepeatingTasksStore.getState().updateTask(id, { name })
      },
    }
  })()

  // Assemble the per-kind glue the TabBar uses. Adding a new tab kind
  // = adding a new entry here; the TabBar is purely presentational and
  // doesn't know what a "session" or "report" is. The registry shape
  // (`Record<TabType, TabKindHandler>`) means the compiler refuses to
  // build if a new kind is added to `TabType` but missed here.
  //
  // Not memoized: the contents close over store snapshots that change
  // every render anyway (sessionMap, processing, unreadSessions, …),
  // so re-building the registry each render is cheaper than tracking
  // every dep. The TabBar takes the registry as a plain prop and the
  // OpenedTab rows aren't memoized either.
  // The session menu shared by the tab strip and every split-pane header,
  // so the labels and order match across surfaces. `flags` comes from the
  // tab when there is one (worker sessions aren't in the sessions list).
  const sessionMenuItemsFor = (
    id: string,
    flags?: {
      isTemp: boolean
      isWorker: boolean
      isRepeatingTaskSession: boolean
      sealedAt: string | null
    },
  ): MenuItem[] => {
    const s = sessionMap.get(id)
    const tab = flags
      ? undefined
      : useTabsStore.getState().tabs.find((t) => t.itemType === 'session' && t.itemId === id)
    const isTemp = flags?.isTemp ?? tab?.isTemp ?? s?.is_temp ?? false
    const isWorker = flags?.isWorker ?? tab?.isWorker ?? s?.is_worker ?? false
    const isRepeating =
      flags?.isRepeatingTaskSession ?? tab?.isRepeatingTaskSession ?? !!s?.repeating_task_id
    // A sealed session is a finished card run: no agent controls. Worker
    // sessions aren't in the sessions list, so the tab's copy is the source.
    const isSealed = !!(flags?.sealedAt ?? tab?.sealedAt ?? s?.sealed_at)
    return [
      { label: 'Rename', onSelect: () => handleRenameItem('session', id) },
      {
        label: 'Memory',
        onSelect: () => setMemorySessionId(id),
        testId: 'session-menu-memory',
      },
      {
        label: 'Auto-switch model',
        hint: sessionAutoswitchOn(id) ? 'On' : 'Off',
        active: sessionAutoswitchOn(id),
        onSelect: () => void setSessionAutoswitch(id, !sessionAutoswitchOn(id)),
        hidden: isSealed,
        testId: 'session-menu-autoswitch',
      },
      {
        label: 'Skills',
        onSelect: () => setSkillsSessionId(id),
        hidden: isSealed,
        testId: 'session-menu-skills',
      },
      // Temp sessions delete themselves when their last tab closes;
      // "Keep session" clears the flag so the session outlives its tab.
      {
        label: 'Keep session',
        onSelect: () => void keepSession(id),
        hidden: !isTemp,
        testId: 'session-menu-keep',
      },
      // Worker sessions are owned by their card and repeating-task
      // sessions are a schedule's run history. Both have their
      // transcript guarded server-side (POST /clear → 409); hide the
      // menu entry rather than render a button that always errors.
      {
        label: 'Clear session',
        onSelect: () => setConfirmClearSessionId(id),
        hidden: isSealed || isWorker || isRepeating,
      },
      {
        label: 'Terminate agent',
        onSelect: () => setConfirmTerminateSessionId(id),
        hidden: isSealed,
      },
      // Same reasoning for delete on worker sessions: backend refuses
      // DELETE /api/sessions/:id with 409. Repeating-task sessions
      // delete fine (just removes the run from the task's history),
      // so the entry stays for them.
      {
        label: 'Delete session',
        danger: true,
        onSelect: () => setConfirmDeleteId(id),
        hidden: isWorker,
      },
    ]
  }
  const openSessionTab = (id: string) => {
    setActiveSession(id)
    navigate('sessions', id)
    void useTabsStore.getState().openTab('session', id)
  }
  const sessionKind: TabKindHandler = {
    isActive: (tab) => view === 'sessions' && activeSessionId === tab.itemId,
    getLiveName: (tab) => sessionMap.get(tab.itemId)?.name ?? null,
    getBadges: (tab, active) => ({
      running: processing.has(tab.itemId),
      unread: !active && unreadSessions.has(tab.itemId),
    }),
    getIcon: (tab) =>
      tab.isTemp
        ? tabIcons.tempSession
        : (tab.sealedAt ?? sessionMap.get(tab.itemId)?.sealed_at)
          ? tabIcons.sealedSession
          : null,
    // Signpost the destructive close: for temp sessions the × deletes
    // the session, not just the chip.
    getCloseTitle: (tab) => (tab.isTemp ? 'Close tab & delete session' : null),
    onActivate: (tab) => {
      setActiveSession(tab.itemId)
      navigate('sessions', tab.itemId)
    },
    onClose: (tab) => {
      if (activeSessionId !== tab.itemId) return
      setActiveSession(null)
      if (view === 'sessions') navigate('sessions', null)
    },
    getMenuItems: (tab) => sessionMenuItemsFor(tab.itemId, tab),
  }
  const projectKind: TabKindHandler = {
    isActive: (tab) => view === 'projects' && activeProjectId === tab.itemId,
    getLiveName: (tab) => projectMap.get(tab.itemId)?.name ?? null,
    getBadges: () => ({ running: false, unread: false }),
    getIcon: () => tabIcons.project,
    onActivate: (tab) => {
      setActiveProject(tab.itemId)
      navigate('projects', tab.itemId)
    },
    onClose: (tab) => {
      if (activeProjectId !== tab.itemId) return
      setActiveProject(null)
      if (view === 'projects') navigate('projects', null)
    },
    getMenuItems: (tab) => [
      { label: 'Rename', onSelect: () => handleRenameItem('project', tab.itemId) },
      {
        label: 'Delete project',
        danger: true,
        onSelect: () => setConfirmDeleteProjectId(tab.itemId),
      },
    ],
  }
  const repeatingTaskKind: TabKindHandler = {
    isActive: (tab) => view === 'repeatingTasks' && activeRepeatingTaskId === tab.itemId,
    getLiveName: (tab) => repeatingTasks.find((t) => t.id === tab.itemId)?.name ?? null,
    getBadges: () => ({ running: false, unread: false }),
    getIcon: () => tabIcons.repeating_task,
    onActivate: (tab) => {
      setActiveRepeatingTaskId(tab.itemId)
      navigate('repeatingTasks', tab.itemId)
    },
    onClose: (tab) => {
      if (activeRepeatingTaskId !== tab.itemId) return
      setActiveRepeatingTaskId(null)
      if (view === 'repeatingTasks') navigate('repeatingTasks', null)
    },
    getMenuItems: (tab) => [
      { label: 'Rename', onSelect: () => handleRenameItem('repeating_task', tab.itemId) },
      {
        label: 'Delete task',
        danger: true,
        onSelect: () => setConfirmDeleteRepeatingTaskId(tab.itemId),
      },
    ],
  }
  const reportKind: TabKindHandler = {
    isActive: (tab) => view === 'reports' && activeReportId === tab.itemId,
    getLiveName: () => null, // reports never rename — t.name from the server is authoritative.
    getBadges: () => ({ running: false, unread: false }),
    getIcon: () => tabIcons.report,
    onActivate: (tab) => {
      setActiveReportId(tab.itemId)
      navigate('reports', tab.itemId)
    },
    onClose: (tab) => {
      if (activeReportId !== tab.itemId) return
      setActiveReportId(null)
      if (view === 'reports') navigate('reports', null)
    },
    // Reports have no delete endpoint and no rename, so the kind-
    // specific menu is empty. The TabBar still layers in "Close tab"
    // at the top, which is enough for the strip.
    getMenuItems: () => [],
  }
  const docReviewKind: TabKindHandler = {
    isActive: (tab) => view === 'docReview' && activeReviewId === tab.itemId,
    // Reviews are renamed only at creation time, so the server-
    // denormalized `tab.name` (the review title) is authoritative.
    getLiveName: () => null,
    getBadges: () => ({ running: false, unread: false }),
    getIcon: () => tabIcons.doc_review,
    onActivate: (tab) => {
      setActiveReviewId(tab.itemId)
      navigate('docReview', tab.itemId)
    },
    onClose: (tab) => {
      if (activeReviewId !== tab.itemId) return
      setActiveReviewId(null)
      if (view === 'docReview') navigate('docReview', null)
    },
    // Deleting a review is a list-page action (it throws away every
    // version and annotation), so the strip menu stays at "Close tab".
    getMenuItems: () => [],
  }
  const openTerminal = (id: string) => {
    setActiveTerminalId(id)
    navigate('terminals', id)
    void useTabsStore.getState().openTab('terminal', id)
  }
  const terminalMenuItems = (id: string): MenuItem[] => [
    { label: 'Pop out', onSelect: () => popOutTerminal(id) },
    {
      label: 'Add to view…',
      onSelect: () => setAddToViewTerminalId(id),
      testId: 'terminal-add-to-view',
    },
    { label: 'Rename', onSelect: () => setRenameTerminalId(id) },
    { divider: true },
    { label: 'Close terminal', danger: true, onSelect: () => setConfirmCloseTerminalId(id) },
  ]
  const terminalKind: TabKindHandler = {
    isActive: (tab) => view === 'terminals' && activeTerminalId === tab.itemId,
    getLiveName: (tab) => terminals.find((t) => t.id === tab.itemId)?.name ?? null,
    getBadges: () => ({ running: false, unread: false }),
    getIcon: () => tabIcons.terminal,
    onActivate: (tab) => openTerminal(tab.itemId),
    // Closing the tab only hides it — the shell keeps running on the host
    // and reopens from the Terminals page. "Close terminal" ends it.
    onClose: (tab) => {
      if (activeTerminalId !== tab.itemId) return
      setActiveTerminalId(null)
      if (view === 'terminals') navigate('terminals', null)
    },
    getMenuItems: (tab) => terminalMenuItems(tab.itemId),
  }
  const tabKindRegistry: TabKindRegistry = {
    session: sessionKind,
    project: projectKind,
    repeating_task: repeatingTaskKind,
    report: reportKind,
    doc_review: docReviewKind,
    terminal: terminalKind,
  }
  const confirmCloseTerminal = async () => {
    const id = confirmCloseTerminalId
    setConfirmCloseTerminalId(null)
    if (!id) return
    try {
      await useTerminalsStore.getState().close(id)
    } catch {
      /* the list shows the terminal again on its next refresh */
    }
    useTabsStore.getState().removeTabsForItem('terminal', id)
    if (activeTerminalId === id) {
      setActiveTerminalId(null)
      if (view === 'terminals') navigate('terminals', null)
    }
  }
  // Terminal tabs stay mounted while open (hidden when not shown), so
  // switching tabs never drops the socket or the scroll position.
  const terminalTabIds = openTabs.filter((t) => t.itemType === 'terminal').map((t) => t.itemId)
  const mountedTerminalIds =
    activeTerminalId && !terminalTabIds.includes(activeTerminalId)
      ? [...terminalTabIds, activeTerminalId]
      : terminalTabIds
  const confirmDeleteRepeatingTask = async () => {
    if (!confirmDeleteRepeatingTaskId) return
    const id = confirmDeleteRepeatingTaskId
    setConfirmDeleteRepeatingTaskId(null)
    try {
      await useRepeatingTasksStore.getState().deleteTask(id)
      if (activeRepeatingTaskId === id) setActiveRepeatingTaskId(null)
    } catch {
      /* ignore */
    }
  }

  return (
    <div className="shell">
      {/* Consent dialog (admins): a plugin another screen asked for, else
          the first one awaiting a decision. Renders nothing otherwise. */}
      <PluginConsentHost />
      {/* Navigation Rail. Sessions / Projects live here so the top tab
          strip can use all of its horizontal space for opened tabs —
          critical on mobile, where the rail becomes a bottom toolbar. */}
      <nav className="rail" aria-label="Primary">
        <div className="rail-top">
          <div className="rail-brand">
            <img src="/favicon.svg" alt="Peckboard" width="24" height="24" />
          </div>
          <button
            className={`rail-btn ${view === 'sessions' && !activeSessionId ? 'active' : ''}`}
            onClick={() => {
              setActiveSession(null)
              navigate('sessions', null)
            }}
            title="Sessions"
            aria-label="Sessions"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'terminals' && !activeTerminalId ? 'active' : ''}`}
            onClick={() => {
              setActiveTerminalId(null)
              navigate('terminals', null)
            }}
            title="Terminals (t: new terminal)"
            aria-label="Terminals"
            data-testid="rail-terminals"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="2" y="3" width="20" height="18" rx="2" />
              <polyline points="6 9 10 12 6 15" />
              <line x1="12" y1="16" x2="17" y2="16" />
            </svg>
          </button>
          {/* Plugin-contributed pages (from /api/plugins), directly below
              Sessions. Each opens as a full-page view (not a modal). */}
          {sidebarItems.map((item) => (
            <button
              key={`${item.plugin}:${item.id}`}
              className={`rail-btn ${
                view === 'pluginPage' && activePluginPageId === `${item.plugin}:${item.id}`
                  ? 'active'
                  : ''
              }`}
              data-testid={`plugin-sidebar-${item.plugin}-${item.id}`}
              onClick={() => {
                setActivePluginPageId(`${item.plugin}:${item.id}`)
                // A plain rail click is not a deep link — drop any query a
                // previous handoff put on the page.
                setPluginPageQuery('')
                navigate('pluginPage', `${item.plugin}:${item.id}`)
              }}
              title={item.label}
              aria-label={item.label}
            >
              <PluginIcon icon={item.icon} />
            </button>
          ))}
          <button
            className={`rail-btn ${view === 'repeatingTasks' ? 'active' : ''}`}
            onClick={() => {
              setActiveRepeatingTaskId(null)
              navigate('repeatingTasks', null)
            }}
            title="Repeating Tasks"
            aria-label="Repeating Tasks"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <polyline points="1 4 1 10 7 10" />
              <polyline points="23 20 23 14 17 14" />
              <path d="M20.49 9A9 9 0 0 0 5.64 5.64L1 10m22 4l-4.64 4.36A9 9 0 0 1 3.51 15" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'agents' ? 'active' : ''}`}
            onClick={() => {
              navigate('agents', null)
            }}
            title="Machines: computers you control remotely"
            aria-label="Machines"
            data-testid="rail-agents"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="2" y="3" width="20" height="14" rx="2" />
              <line x1="8" y1="21" x2="16" y2="21" />
              <line x1="12" y1="17" x2="12" y2="21" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'projects' && !activeProjectId ? 'active' : ''}`}
            onClick={() => {
              setActiveProject(null)
              navigate('projects', null)
            }}
            title="Projects"
            aria-label="Projects"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="3" y="3" width="7" height="18" rx="1" />
              <rect x="14" y="3" width="7" height="11" rx="1" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'reports' ? 'active' : ''}`}
            onClick={() => {
              setActiveReportId(null)
              navigate('reports')
            }}
            title="Reports"
            aria-label="Reports"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
              <polyline points="14 2 14 8 20 8" />
              <line x1="16" y1="13" x2="8" y2="13" />
              <line x1="16" y1="17" x2="8" y2="17" />
              <polyline points="10 9 9 9 8 9" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'views' ? 'active' : ''}`}
            onClick={() => {
              setActiveViewId(null)
              navigate('views', null)
            }}
            title="Views"
            aria-label="Views"
            data-testid="rail-views"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <line x1="12" y1="3" x2="12" y2="21" />
              <line x1="12" y1="12" x2="21" y2="12" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'docReview' ? 'active' : ''}`}
            onClick={() => {
              setActiveReviewId(null)
              navigate('docReview', null)
            }}
            title="Review"
            aria-label="Review"
            data-testid="review-nav"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h5" />
              <polyline points="14 3 14 9 20 9" />
              <line x1="8" y1="13" x2="12" y2="13" />
              <path d="M18.5 13.5 21 16l-4.5 4.5H14v-2.5z" />
            </svg>
          </button>
          <button
            className={`rail-btn ${view === 'usage' ? 'active' : ''}`}
            onClick={() => navigate('usage')}
            title="Usage"
            aria-label="Usage"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M3 3v18h18" />
              <rect x="7" y="11" width="3" height="6" />
              <rect x="13" y="7" width="3" height="10" />
            </svg>
          </button>
          <div className="rail-separator" aria-hidden="true" />
          <button
            className={`rail-btn ${view === 'folders' ? 'active' : ''}`}
            onClick={() => navigate('folders')}
            title="Folders"
            aria-label="Folders"
          >
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
            </svg>
          </button>
        </div>
        <div className="rail-bottom">
          {authenticated && (
            <VoiceListenButton
              onAssistantPage={view === 'assistant'}
              onOpenAssistant={() => navigate('assistant')}
            />
          )}
          <div
            className={`rail-status ${connected ? 'online' : ''}`}
            title={connected ? 'Connected' : 'Disconnected'}
            role="status"
            aria-label={connected ? 'Connected' : 'Disconnected'}
          />
          <div className="user-menu" ref={userMenuRef}>
            <button
              className="rail-btn rail-avatar"
              onClick={(e) => {
                const rect = e.currentTarget.getBoundingClientRect()
                setUserMenuAnchor({
                  left: rect.right + 8,
                  bottom: window.innerHeight - rect.top + 8,
                })
                setUserMenuOpen((open) => !open)
              }}
              title={user?.username}
              aria-label="User menu"
              aria-haspopup="menu"
              aria-expanded={userMenuOpen}
            >
              {user?.username?.charAt(0).toUpperCase() || '?'}
            </button>
            {userMenuOpen &&
              createPortal(
                <div
                  className="user-menu-dropdown"
                  role="menu"
                  style={railIsTopbar ? undefined : (userMenuAnchor ?? undefined)}
                >
                  <div className="user-menu-header">
                    <div className="user-menu-name">{user?.username}</div>
                    <div className="user-menu-role">{user?.role}</div>
                  </div>
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setUserMenuOpen(false)
                      setSettingsSub(null)
                      navigate('settings')
                    }}
                  >
                    Settings
                  </button>
                  {uiPanels.map((panel) => (
                    <button
                      key={`${panel.plugin}:${panel.id}`}
                      type="button"
                      role="menuitem"
                      data-testid={`user-menu-plugin-${panel.plugin}-${panel.id}`}
                      onClick={() => {
                        setUserMenuOpen(false)
                        setOpenPanel(panel)
                      }}
                    >
                      {panel.title}
                    </button>
                  ))}
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="user-menu-getting-started"
                    onClick={() => {
                      setUserMenuOpen(false)
                      useGettingStartedStore.getState().show()
                      navigate('welcome')
                    }}
                  >
                    Getting started
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="user-menu-shortcuts"
                    onClick={() => {
                      setUserMenuOpen(false)
                      setShowShortcuts(true)
                    }}
                  >
                    Keyboard shortcuts <kbd className="user-menu-kbd">?</kbd>
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setUserMenuOpen(false)
                      setShowChangePassword(true)
                    }}
                  >
                    Change password
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    className="user-menu-danger"
                    onClick={() => {
                      setUserMenuOpen(false)
                      logout()
                    }}
                  >
                    Sign out
                  </button>
                </div>,
                document.body,
              )}
          </div>
        </div>
      </nav>

      {/* Main Content */}
      <main className="content">
        <TabBar
          kinds={tabKindRegistry}
          onNewSession={() => setShowNewSession(true)}
          onNewView={() => setShowNewView(true)}
        />
        {announcement && (
          <div className="announcement-banner">
            <div className="announcement-content">
              <strong>{announcement.title}</strong>
              <span>{announcement.message}</span>
            </div>
            <button className="announcement-dismiss" onClick={dismissAnnouncement} type="button">
              Dismiss
            </button>
          </div>
        )}
        <ConnectionBanner connected={connected} />
        <RestartPendingBanner />
        <AskpassDialog />
        <EnvUnlockDialog />
        {/* The tab strip's panel. Every chip's `aria-controls` points at
            this id, so AT can jump from a tab to the view it opened. */}
        <div id="view-panel" className="view-panel" role="tabpanel" aria-label="Current view">
          <ErrorBoundary
            label="view"
            resetKey={`${view}:${activeSessionId}:${activeProjectId}:${sessionSub}`}
          >
            {view === 'sessions' &&
              (activeSessionId ? (
                sessionSub === 'todos' ? (
                  <SessionTodosView
                    sessionId={activeSessionId}
                    onBack={() => navigate('sessions', activeSessionId, 'chat')}
                  />
                ) : pluginSubItemId(sessionSub) &&
                  sessionItems.find((i) => i.id === pluginSubItemId(sessionSub)) ? (
                  (() => {
                    const item = sessionItems.find((i) => i.id === pluginSubItemId(sessionSub))!
                    return (
                      <PluginFullPage
                        title={item.label}
                        plugin={item.plugin}
                        path={item.path}
                        scope={{ sessionId: activeSessionId }}
                        onBack={() => navigate('sessions', activeSessionId, 'chat')}
                        popups={item.popups}
                      />
                    )
                  })()
                ) : (
                  <SessionWorkspace
                    sessionId={activeSessionId}
                    onOpenTodos={() => navigate('sessions', activeSessionId, 'todos')}
                    pluginItems={sessionItems}
                    onOpenPlugin={(id) => navigate('sessions', activeSessionId, `plugin:${id}`)}
                    getSessionMenuItems={(id) => sessionMenuItemsFor(id)}
                    onOpenSessionTab={openSessionTab}
                  />
                )
              ) : (
                <div className="list-view">
                  <ListViewHeader
                    title="Sessions"
                    actionLabel="+ New session"
                    onAction={() => setShowNewSession(true)}
                    extras={
                      chatSessions.length > 0 || sessionSearchActive ? (
                        <input
                          className="list-view-search"
                          type="search"
                          placeholder="Search sessions…"
                          aria-label="Search sessions by name"
                          data-testid="session-filter"
                          value={sessionFilterInput}
                          onChange={(e) => setSessionFilterInput(e.target.value)}
                        />
                      ) : undefined
                    }
                  />
                  {!sessionSearchActive && (
                    <GettingStarted
                      onConnectAi={() => {
                        setSettingsSub('providers')
                        navigate('settings', 'providers')
                      }}
                      onNewSession={() => setShowNewSession(true)}
                      onNewProject={() => setShowNewProject(true)}
                      onOpenProjects={() => {
                        setActiveProject(null)
                        navigate('projects', null)
                      }}
                      onOpenWelcome={() => navigate('welcome')}
                    />
                  )}
                  <List
                    items={sessionSearchActive ? chatSessionSearchResults : chatSessions}
                    getKey={(s) => s.id}
                    activeId={activeSessionId}
                    onActivate={(s) => {
                      setActiveSession(s.id)
                      useTabsStore.getState().openTab('session', s.id)
                    }}
                    selectedIds={selectedSessions}
                    onToggleSelected={(s) => toggleSessionSelected(s.id)}
                    onClearSelection={() => setSelectedSessions(new Set())}
                    bulkActions={[
                      {
                        label: 'Mark as read',
                        onClick: () => {
                          for (const id of Array.from(selectedSessions)) markSessionRead(id)
                          setSelectedSessions(new Set())
                        },
                        hidden: ![...selectedSessions].some((id) => unreadSessions.has(id)),
                      },
                      // Destructive, so it always goes through a confirm.
                      {
                        label: 'Delete',
                        danger: true,
                        onClick: () => {
                          setBulkDeleteError(null)
                          setConfirmBulkDelete(true)
                        },
                      },
                    ]}
                    renderItem={(s) => (
                      <>
                        {processing.has(s.id) && <span className="processing-dot" />}
                        {!processing.has(s.id) && unreadSessions.has(s.id) && (
                          <span className="unread-dot" />
                        )}
                        <span className="list-view-name">{s.name}</span>
                        <span className="list-view-meta">
                          {s.is_temp && <span className="list-view-tag">temp</span>}
                          {s.sealed_at && (
                            <span
                              className="list-view-tag"
                              title={s.sealed_reason ?? 'Finished run — read-only'}
                            >
                              Sealed
                            </span>
                          )}
                          {folderMap.get(s.folder_id) && (
                            <span className="list-view-tag">{folderMap.get(s.folder_id)}</span>
                          )}
                          <span className="list-view-time">
                            {formatRelativeTime(s.last_activity)}
                          </span>
                        </span>
                      </>
                    )}
                    onScroll={(e) => {
                      const el = e.currentTarget
                      if (el.scrollHeight - el.scrollTop - el.clientHeight >= 200) return
                      if (sessionSearchActive) {
                        if (!sessionSearchNextCursor || sessionSearchLoading) return
                        void fetchMoreSessionSearch()
                        return
                      }
                      if (!sessionsNextCursor || sessionsLoadingMore) return
                      void fetchMoreSessions()
                    }}
                    emptyState={
                      sessionSearchActive ? (
                        <div className="list-view-empty" data-testid="session-filter-empty">
                          <p>No sessions match “{sessionFilterInput.trim()}”</p>
                        </div>
                      ) : (
                        <EmptyState
                          title="No sessions yet"
                          body="Chat with an AI helper here. Ask for what you need in plain words, and it can work on the files in your folder."
                          term="session"
                          actionLabel="Start your first chat"
                          onAction={() => setShowNewSession(true)}
                          testId="sessions-empty"
                        />
                      )
                    }
                    footer={
                      (sessionSearchActive ? sessionSearchLoading : sessionsLoadingMore) ? (
                        <div className="list-view-loading-more" data-testid="sessions-loading-more">
                          Loading more sessions…
                        </div>
                      ) : null
                    }
                  />
                </div>
              ))}
            {view === 'projects' &&
              (activeProjectId ? (
                sessionSub === 'todos' ? (
                  <ProjectTodosView
                    projectId={activeProjectId}
                    onClose={() => navigate('projects', activeProjectId, 'chat')}
                  />
                ) : pluginSubItemId(sessionSub) &&
                  projectItems.find((i) => i.id === pluginSubItemId(sessionSub)) ? (
                  (() => {
                    const item = projectItems.find((i) => i.id === pluginSubItemId(sessionSub))!
                    return (
                      <PluginFullPage
                        title={item.label}
                        plugin={item.plugin}
                        path={item.path}
                        scope={{ projectId: activeProjectId }}
                        onBack={() => navigate('projects', activeProjectId, 'chat')}
                        popups={item.popups}
                      />
                    )
                  })()
                ) : (
                  <KanbanBoard
                    projectId={activeProjectId}
                    onOpenTodos={() => navigate('projects', activeProjectId, 'todos')}
                    pluginItems={projectItems}
                    onOpenPlugin={(id) => navigate('projects', activeProjectId, `plugin:${id}`)}
                  />
                )
              ) : (
                <div className="list-view">
                  <ProjectList onNewProject={() => setShowNewProject(true)} />
                </div>
              ))}
            {view === 'repeatingTasks' && (
              <RepeatingTasksView
                activeTaskId={activeRepeatingTaskId}
                onNavigate={(id) => {
                  setActiveRepeatingTaskId(id)
                  navigate('repeatingTasks', id)
                  if (id) useTabsStore.getState().openTab('repeating_task', id)
                }}
                onOpenSession={(id) => {
                  setActiveSession(id)
                  navigate('sessions', id)
                  useTabsStore.getState().openTab('session', id)
                }}
              />
            )}
            {view === 'agents' && <AgentsView />}
            {view === 'assistant' && (
              <Suspense fallback={null}>
                <AssistantPage />
              </Suspense>
            )}
            {view === 'views' && (
              <ViewsPage
                activeViewId={activeViewId}
                onNavigate={(id) => {
                  setActiveViewId(id)
                  navigate('views', id)
                }}
                getSessionMenuItems={(id) => sessionMenuItemsFor(id)}
                onOpenSessionTab={openSessionTab}
                onOpenTerminalTab={openTerminal}
                onOpenProject={(id) => {
                  setActiveProject(id)
                  navigate('projects', id)
                }}
                onOpenReport={(folder, file) => {
                  const id = reportTabId(folder, file)
                  setActiveReportId(id)
                  navigate('reports', id)
                  useTabsStore.getState().openTab('report', id)
                }}
              />
            )}
            {view === 'usage' && <UsageDashboard />}
            {view === 'welcome' && (
              <WelcomePage
                onAction={(action) => {
                  if (action === 'connectAi' || action === 'skills' || action === 'plugins') {
                    const sub =
                      action === 'connectAi'
                        ? 'providers'
                        : action === 'skills'
                          ? 'browse'
                          : 'registry'
                    setSettingsSub(sub)
                    navigate('settings', sub)
                  } else if (action === 'newSession' || action === 'mockup') {
                    setShowNewSession(true)
                  } else if (action === 'newProject') {
                    setShowNewProject(true)
                  } else if (action === 'openProjects') {
                    setActiveProject(null)
                    navigate('projects', null)
                  } else if (action === 'views') {
                    setActiveViewId(null)
                    navigate('views', null)
                  } else if (action === 'repeatingTasks') {
                    setActiveRepeatingTaskId(null)
                    navigate('repeatingTasks', null)
                  } else if (action === 'assistant') {
                    navigate('assistant')
                  }
                }}
              />
            )}
            {view === 'pluginPage' &&
              (() => {
                const [pl, itemId] = (activePluginPageId ?? '').split(':')
                const item = sidebarItems.find((i) => i.plugin === pl && i.id === itemId)
                return item ? (
                  <PluginFullPage
                    title={item.label}
                    plugin={item.plugin}
                    path={item.path}
                    scope={{}}
                    search={pluginPageQuery}
                    onBack={() => navigate('sessions', null)}
                    popups={item.popups}
                  />
                ) : pluginsLoaded ? (
                  // The plugin was uninstalled (or its page id changed) while
                  // a tab/bookmark still pointed at it. Say so and offer a way
                  // out instead of rendering an unexplained blank pane.
                  <div className="list-view">
                    <div className="list-view-empty" data-testid="plugin-page-missing">
                      <p>That page is no longer available.</p>
                      <p>The plugin that provided it was removed or renamed.</p>
                      <button
                        type="button"
                        className="list-view-empty-action"
                        data-testid="plugin-page-missing-back"
                        onClick={() => navigate('sessions', null)}
                      >
                        Go to Sessions
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className="list-view">
                    <div className="chat-loading">
                      <div className="loading-spinner" />
                    </div>
                  </div>
                )
              })()}
            {view === 'folders' &&
              (activeFolderId && sessionSub === 'repos' ? (
                <RepoBrowserPage
                  folderId={activeFolderId}
                  pluginItems={folderItems}
                  onOpenPlugin={(itemId) => {
                    navigate('folders', activeFolderId, `plugin:${itemId}`)
                  }}
                  onOpenPluginForRepo={(itemId, repoPath) => {
                    // Repo-scoped launch: same plugin route, plus ?repo= so
                    // the page opens directly on that repo (PluginFullPage
                    // forwards the query into the iframe).
                    navigate('folders', activeFolderId, `plugin:${itemId}`)
                    history.replaceState(
                      null,
                      '',
                      `/folders/${activeFolderId}/plugin/${itemId}?repo=${encodeURIComponent(repoPath)}`,
                    )
                  }}
                  onBack={() => {
                    setActiveFolderId(null)
                    navigate('folders', null)
                  }}
                />
              ) : activeFolderId && sessionSub === 'files' ? (
                <Suspense fallback={null}>
                  <FilesPage
                    folderId={activeFolderId}
                    onBack={() => {
                      setActiveFolderId(null)
                      navigate('folders', null)
                    }}
                  />
                </Suspense>
              ) : activeFolderId &&
                pluginSubItemId(sessionSub) &&
                folderItems.find((i) => i.id === pluginSubItemId(sessionSub)) ? (
                (() => {
                  const item = folderItems.find((i) => i.id === pluginSubItemId(sessionSub))!
                  return (
                    <PluginFullPage
                      title={item.label}
                      plugin={item.plugin}
                      path={item.path}
                      scope={{ folderId: activeFolderId }}
                      popups={item.popups}
                      onBack={() => {
                        setActiveFolderId(null)
                        navigate('folders', null)
                      }}
                    />
                  )
                })()
              ) : (
                <FoldersPage
                  pluginItems={folderItems}
                  onOpenPlugin={(folderId, itemId) => {
                    setActiveFolderId(folderId)
                    navigate('folders', folderId, `plugin:${itemId}`)
                  }}
                  onOpenRepos={(folderId) => {
                    setActiveFolderId(folderId)
                    navigate('folders', folderId, 'repos')
                  }}
                  onOpenFiles={(folderId) => {
                    setActiveFolderId(folderId)
                    navigate('folders', folderId, 'files')
                  }}
                />
              ))}
            {view === 'reports' &&
              (activeReportId ? (
                (() => {
                  const parsed = parseReportTabId(activeReportId)
                  if (!parsed) {
                    // Malformed id: drop back to the index.
                    setActiveReportId(null)
                    return null
                  }
                  return (
                    <ReportView
                      folder={parsed.folder}
                      file={parsed.file}
                      onBack={() => {
                        setActiveReportId(null)
                        navigate('reports', null)
                      }}
                      onOpenSession={(id) => {
                        setActiveSession(id)
                        navigate('sessions', id)
                        useTabsStore.getState().openTab('session', id)
                      }}
                    />
                  )
                })()
              ) : (
                <ReportBrowser
                  onOpenReport={(folder, file) => {
                    const id = reportTabId(folder, file)
                    setActiveReportId(id)
                    navigate('reports', id)
                    useTabsStore.getState().openTab('report', id)
                  }}
                />
              ))}
            {view === 'plan' && (
              <PlanView
                planId={activePlanId}
                onBack={() => window.history.back()}
                onOpenSession={(sid) => {
                  setActiveSession(sid)
                  navigate('sessions', sid)
                  useTabsStore.getState().openTab('session', sid)
                }}
              />
            )}
            <Suspense
              fallback={
                view === 'terminals' ? (
                  <div className="list-view">
                    <div className="chat-loading">
                      <div className="loading-spinner" />
                    </div>
                  </div>
                ) : null
              }
            >
              {view === 'terminals' && !activeTerminalId && (
                <TerminalsPage
                  activeId={activeTerminalId}
                  onOpen={openTerminal}
                  onNew={() => setShowNewTerminal(true)}
                  onClosed={(id) => useTabsStore.getState().removeTabsForItem('terminal', id)}
                  onAddToView={setAddToViewTerminalId}
                />
              )}
              {mountedTerminalIds.map((id) => (
                <TerminalView
                  key={id}
                  terminalId={id}
                  active={view === 'terminals' && activeTerminalId === id}
                />
              ))}
            </Suspense>
            {view === 'docReview' &&
              (activeReviewId ? (
                <ReviewView
                  key={activeReviewId}
                  reviewId={activeReviewId}
                  onBack={() => {
                    setActiveReviewId(null)
                    navigate('docReview', null)
                  }}
                />
              ) : (
                <ReviewListView />
              ))}
            {view === 'settings' && (
              <SettingsPage
                key={settingsSub ?? 'root'}
                onBack={() => navigate('sessions')}
                initialSubPage={settingsSub}
              />
            )}
          </ErrorBoundary>
        </div>
      </main>
      {authenticated && <MockupPane />}

      {authenticated && <SoundsListener />}
      {/* For admins, only once setup is known complete: never over the wizard. */}
      {authenticated && (user?.role !== 'admin' || setupCompleted === true) && <WhatsNew />}
      {/* On the Assistant page its transcript drawer hosts the panel; anywhere
          else this is the live conversation's compact view. */}
      {authenticated && view !== 'assistant' && (
        <VoiceDock onExpand={() => navigate('assistant')} />
      )}
      {agentNav && (
        <Toast
          key={agentNav.key}
          message={agentNav.message}
          actionLabel="Back"
          onAction={agentNavBack}
          onDismiss={dismissAgentNav}
          testId="agent-nav-toast"
        />
      )}
      {authenticated && user?.role === 'admin' && <MarketplaceNotices />}
      {showShortcuts && <ShortcutsModal onClose={() => setShowShortcuts(false)} />}
      {showNewView && (
        <NewViewModal
          onClose={() => setShowNewView(false)}
          onCreated={(id) => {
            setShowNewView(false)
            setActiveViewId(id)
            navigate('views', id)
          }}
        />
      )}
      {showNewSession && (
        <NewSessionModal
          onClose={() => setShowNewSession(false)}
          onCreated={(id) => {
            // Creating a session must land the user in it from anywhere in
            // the app. `view` is the single full-page selector, and the
            // activeSessionId→URL effect only runs while view === 'sessions',
            // so selecting alone leaves a full-page view (Settings, Reports,
            // Usage, …) up with the new tab unselected. Same activation
            // triple every other create path uses.
            setActiveSession(id)
            navigate('sessions', id, 'chat')
            useTabsStore.getState().openTab('session', id)
          }}
        />
      )}
      {setupCompleted === false && user?.role === 'admin' && (
        <SetupWizard
          progress={setupProgress}
          onDone={(next, sessionId) => {
            setSetupCompleted(true)
            if (next === 'try' && sessionId) {
              // "Try it now": the chat already exists with its first message.
              setActiveSession(sessionId)
              navigate('sessions', sessionId, 'chat')
              void useTabsStore.getState().openTab('session', sessionId)
              return
            }
            // "Show me around" opens the Welcome page; the other two open
            // their create dialogs on Sessions.
            if (next === 'tour') {
              navigate('welcome')
              return
            }
            navigate('sessions', null)
            if (next === 'chat') setShowNewSession(true)
            else if (next === 'project') setShowNewProject(true)
          }}
        />
      )}
      {showNewTerminal && (
        <Suspense fallback={null}>
          <NewTerminalModal
            onClose={() => setShowNewTerminal(false)}
            onCreated={(t) => {
              setShowNewTerminal(false)
              openTerminal(t.id)
            }}
          />
        </Suspense>
      )}
      {addToViewTerminalId && (
        <Suspense fallback={null}>
          <AddToViewModal
            terminalId={addToViewTerminalId}
            onClose={() => setAddToViewTerminalId(null)}
            onAdded={(viewId) => {
              setAddToViewTerminalId(null)
              setActiveViewId(viewId)
              navigate('views', viewId)
            }}
          />
        </Suspense>
      )}
      {renameTerminalId && (
        <RenameModal
          title="Rename terminal"
          label="Terminal name"
          initialValue={terminals.find((t) => t.id === renameTerminalId)?.name ?? ''}
          onSubmit={(name) => useTerminalsStore.getState().rename(renameTerminalId, name)}
          onClose={() => setRenameTerminalId(null)}
        />
      )}
      {confirmCloseTerminalId && (
        <ConfirmDialog
          title="Close terminal"
          message="Close this terminal? The remote shell is ended and anything running in it stops."
          confirmLabel="Close"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmCloseTerminal}
          onCancel={() => setConfirmCloseTerminalId(null)}
        />
      )}
      {showNewProject && <NewProjectModal onClose={() => setShowNewProject(false)} />}
      {showChangePassword && (
        <ChangePasswordModal mode={{ kind: 'self' }} onClose={() => setShowChangePassword(false)} />
      )}
      {openPanel && (
        <PluginPanelModal
          title={openPanel.title}
          plugin={openPanel.plugin}
          path={openPanel.path}
          onClose={() => setOpenPanel(null)}
          popups={openPanel.popups}
        />
      )}
      {confirmDeleteId && (
        <ConfirmDialog
          title="Delete session"
          message="Delete this session and all its events?"
          confirmLabel="Delete"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmDelete}
          onCancel={() => setConfirmDeleteId(null)}
        />
      )}
      {confirmBulkDelete && (
        <ConfirmDialog
          title={`Delete ${selectedSessions.size} session${selectedSessions.size === 1 ? '' : 's'}`}
          message={`Delete ${selectedSessions.size === 1 ? 'this session' : `these ${selectedSessions.size} sessions`} and all their events? Running agents are stopped. This can't be undone.`}
          confirmLabel="Delete"
          cancelLabel="Cancel"
          danger
          busy={bulkDeleteBusy}
          busyLabel="Deleting…"
          error={bulkDeleteError}
          onConfirm={confirmBulkDeleteSessions}
          onCancel={() => setConfirmBulkDelete(false)}
        />
      )}
      {confirmDeleteProjectId && (
        <ConfirmDialog
          title="Delete project"
          message="Delete this project and all its cards?"
          confirmLabel="Delete"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmDeleteProject}
          onCancel={() => setConfirmDeleteProjectId(null)}
        />
      )}
      {confirmClearSessionId && (
        <ConfirmDialog
          title="Clear session"
          message="Clear all messages in this session? This cannot be undone."
          confirmLabel="Clear"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmClearSession}
          onCancel={() => setConfirmClearSessionId(null)}
        />
      )}
      {confirmTerminateSessionId && (
        <ConfirmDialog
          title="Terminate agent"
          message="Terminate the agent process? Any in-flight turn will be interrupted. The next message will start a fresh process."
          confirmLabel="Terminate"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmTerminateSession}
          onCancel={() => setConfirmTerminateSessionId(null)}
        />
      )}
      {confirmDeleteRepeatingTaskId && (
        <ConfirmDialog
          title="Delete repeating task"
          message="Delete this task? Previously spawned sessions are kept but the schedule will stop."
          confirmLabel="Delete"
          cancelLabel="Cancel"
          danger
          onConfirm={confirmDeleteRepeatingTask}
          onCancel={() => setConfirmDeleteRepeatingTaskId(null)}
        />
      )}
      {memorySessionId && (
        <SessionMemoryModal sessionId={memorySessionId} onClose={() => setMemorySessionId(null)} />
      )}
      {skillsSessionId && (
        <SessionSkillsModal sessionId={skillsSessionId} onClose={() => setSkillsSessionId(null)} />
      )}
      {renameSpec && (
        <RenameModal
          title={renameSpec.title}
          label={renameSpec.label}
          initialValue={renameSpec.current}
          onSubmit={renameSpec.submit}
          onClose={() => setRenameTarget(null)}
        />
      )}
    </div>
  )
}

export default App
