import { useEffect, useState, type ReactNode } from 'react'
import { useAuthStore, authedFetch } from '../store/auth'
import { useMarketplaceStore, waitingItems } from '../store/marketplace'
import { useResourcesStore } from '../store/resources'
import { useProviderSetupStore } from '../store/providerSetup'
import { useUiStore } from '../store/ui'
import { useMediaQuery } from '../hooks/useMediaQuery'
import type { Theme } from '../util/themeColor'
import {
  THEME_KEY,
  HUE_KEY,
  ACCENT_PRESETS,
  FONT_SIZES,
  type FontSize,
  type Density,
  type MotionPref,
  getStoredTheme,
  applyTheme,
  getStoredHue,
  applyHue,
  getStoredFontSize,
  setFontSize,
  getStoredDensity,
  setDensity,
  getStoredMotion,
  setMotion,
} from '../util/appearance'
import {
  EVENT_SOUND_KINDS,
  INTERFACE_SOUND_KINDS,
  SOUND_META,
  loadSoundPrefs,
  saveSoundPrefs,
  previewSound,
  type SoundKind,
  type SoundPrefs,
} from '../util/sounds'
import ClaudeAccountsSection from './ClaudeAccountsSection'
import ProviderSetupPanel from './ProviderSetupPanel'
import GrokAccountsSection from './GrokAccountsSection'
import KimiAccountsSection from './KimiAccountsSection'
import AgentSandboxSection from './AgentSandboxSection'
import ApprovedCommandsSection from './ApprovedCommandsSection'
import CodexAccountsSection from './CodexAccountsSection'
import SoftwareUpdate from './SoftwareUpdate'
import CustomWorkflowsSection from './CustomWorkflowsSection'
import PluginSettingsForm from './PluginSettingsForm'
import SystemPromptsSection from './SystemPromptsSection'
import ModelPicker from './ModelPicker'
import ModelAvailabilitySection from './ModelAvailabilitySection'
import OllamaPullModel from './OllamaPullModel'
import PluginsSection from './PluginsSection'
import ChangePasswordModal from './ChangePasswordModal'
import MfaSetupModal, { MfaActionModal } from './MfaSetupModal'
import UserManagement from './UserManagement'
import PluginRegistryPanel from './PluginRegistryPanel'
import McpServersSection from './McpServersSection'
import MemorySettingsSection from './MemorySettingsSection'
import RetentionSettingsSection from './RetentionSettingsSection'
import DatabaseMaintenanceSection from './DatabaseMaintenanceSection'
import LinkPreviewSettingsSection from './LinkPreviewSettingsSection'
import TlsSettingsSection from './TlsSettingsSection'
import EnvVarsSection from './EnvVarsSection'
import SshKeysSection from './SshKeysSection'
import RemoteAccessSection from './RemoteAccessSection'
import ExternalAccessSection from './ExternalAccessSection'
import AgentVarsSection from './AgentVarsSection'
import AssistantMirrorSection from './AssistantMirrorSection'
import PushNotificationsSection from './PushNotificationsSection'
import ConfirmDialog from './ConfirmDialog'
import ProviderBasePrompt, { type ProviderPrompt } from './ProviderBasePrompt'
import ProviderModelTiers from './ProviderModelTiers'
import VoiceSettingsSection from './VoiceSettingsSection'
import TeamsSection from './teams/TeamsSection'
import MarketplaceRequests from './marketplace/MarketplaceRequests'
import MarketplaceBrowse from './marketplace/MarketplaceBrowse'
import MarketplaceInstalled from './marketplace/MarketplaceInstalled'
import WebsiteAccount from './marketplace/WebsiteAccount'

interface KeepAliveRun {
  provider: string
  account_id: string | null
  label: string
  at: string
}

interface ServerConfig {
  port: number
  https_port: number
  host: string
  data_dir: string
  keep_alive_hours: number
  keepalive_last_runs: KeepAliveRun[]
}

interface BackupStatus {
  scheduled: boolean
  intervalHours: number | null
  dir: string | null
  retention: number | null
}

interface ProviderInfo {
  id: string
  display_name: string
  hidden: boolean
}

function formatInterval(hours: number): string {
  if (hours === 0) return 'Keep-alive is disabled.'
  return hours === 1 ? 'Runs every hour.' : `Runs every ${hours} hours.`
}

function formatWhen(at: string): string {
  const d = new Date(at)
  return isNaN(d.getTime()) ? at : d.toLocaleString()
}
type SubPage =
  | 'account'
  | 'appearance'
  | 'sounds'
  | 'assistant'
  | 'chat'
  | 'prompts'
  | 'workflows'
  | 'variables'
  | 'requests'
  | 'browse'
  | 'installed'
  | 'teams'
  | 'website-account'
  | 'providers'
  | 'mcp'
  | 'ssh-keys'
  | 'remote-access'
  | 'external-access'
  | 'plugins'
  | 'registry'
  | 'server'
  | 'security'
  | 'data'
  | 'tls'
  | 'users'

/** Pages that moved into Marketplace, by their old id. */
function legacyPage(id: string | null): string | null {
  if (id === 'skills') {
    return new URLSearchParams(window.location.search).has('subscribe') ? 'browse' : 'installed'
  }
  if (id === 'websites') return 'website-account'
  return id
}

/** `?type=` on Browse (the Assistant dialog's "Browse more" uses it). */
function browseType(): 'all' | 'skill' | 'assistant' | 'memory' {
  const t = new URLSearchParams(window.location.search).get('type')
  return t === 'skill' || t === 'assistant' || t === 'memory' ? t : 'all'
}

/** `?subscribe=<name>`: the peckboard.com "Add to Peckboard" link. */
function subscribeName(): string | null {
  return new URLSearchParams(window.location.search).get('subscribe')
}

/** `?view=` on Installed (the old Skills page's `?tab=` still works). */
function installedView():
  | 'skills'
  | 'presets'
  | 'memory'
  | 'merge-requests'
  | 'groups'
  | 'sources'
  | 'team-memory' {
  const p = new URLSearchParams(window.location.search)
  const v = p.get('view') ?? p.get('tab')
  switch (v) {
    case 'presets':
    case 'memory':
    case 'merge-requests':
    case 'groups':
    case 'sources':
    case 'team-memory':
      return v
    default:
      return 'skills'
  }
}

interface PageDef {
  id: SubPage
  title: string
  blurb: string
  adminOnly?: boolean
}

/**
 * Settings is a grouped two-pane layout: a sidebar of sub-pages under
 * group headers (persistent on desktop, hub list on mobile) and the
 * active sub-page's sections. Groups are purely visual — every page
 * keeps a stable id that doubles as the `/settings/<id>` URL segment
 * and the `settings-nav-<id>` test id.
 *
 * `adminOnly` sub-pages are hidden from non-admins because everything on
 * them mutates host-wide state (the Claude permission gate, the approved
 * command list, the global MCP server list, the binary itself). The
 * routes behind them are admin-gated server-side — this only keeps the
 * UI honest about what the API will accept.
 */
const GROUPS: { title: string | null; pages: PageDef[] }[] = [
  {
    title: null,
    pages: [
      { id: 'account', title: 'Account', blurb: 'Your user info, password, 2FA and confirmations' },
    ],
  },
  {
    title: 'General',
    pages: [
      { id: 'appearance', title: 'Appearance', blurb: 'Theme, accent, text size, density, motion' },
      {
        id: 'sounds',
        title: 'Sounds',
        blurb: 'Clicks, errors, and chimes for questions, finished runs, limits',
      },
      {
        id: 'assistant',
        title: 'Assistant',
        blurb: 'Spoken voice, rate, language, model, and the conversation mirror',
      },
      {
        id: 'chat',
        title: 'Chat & Models',
        blurb: 'Default model, caveman mode and the pre-hatcher model',
      },
    ],
  },
  {
    title: 'Agents',
    pages: [
      {
        id: 'prompts',
        title: 'System Prompts',
        blurb: 'Named prompts the cost-aware auto-switch picks from',
      },
      {
        id: 'workflows',
        title: 'Workflows',
        blurb: 'Define custom step sequences for projects and cards',
        adminOnly: true,
      },
      {
        id: 'variables',
        title: 'Variables',
        blurb: 'Environment variables and shared agent variables',
      },
    ],
  },
  {
    title: 'Marketplace',
    pages: [
      {
        id: 'requests',
        title: 'Requests',
        blurb: 'What the websites and your teams ask of this server',
        adminOnly: true,
      },
      {
        id: 'browse',
        title: 'Browse',
        blurb: 'Skills, assistant presets and memory from the hub, teams and sources',
      },
      {
        id: 'installed',
        title: 'Installed',
        blurb: 'Skills, presets and memory on this server, groups and sources',
      },
      {
        id: 'teams',
        title: 'Teams',
        blurb: "Link this server with your coworkers' servers",
        adminOnly: true,
      },
      {
        id: 'website-account',
        title: 'Website account',
        blurb: 'Sign-ins, signed-in browsers and what the websites did',
        adminOnly: true,
      },
    ],
  },
  {
    title: 'Connections',
    pages: [
      {
        id: 'providers',
        title: 'Providers & Accounts',
        blurb: 'Toggle providers, sign in accounts, and edit each plugin settings form',
      },
      {
        id: 'mcp',
        title: 'MCP Servers',
        blurb: 'External tool servers injected into agent sessions',
        adminOnly: true,
      },
      {
        id: 'ssh-keys',
        title: 'SSH Keys',
        blurb: 'Keys SSH hosts and plugins authenticate with',
      },
      {
        id: 'remote-access',
        title: 'Remote Access',
        blurb: 'Reach this server from anywhere through the relay',
        adminOnly: true,
      },
      {
        id: 'external-access',
        title: 'External Access',
        blurb: 'OAuth clients that let outside systems call the MCP server',
        adminOnly: true,
      },
    ],
  },
  {
    title: 'Plugins',
    pages: [
      {
        id: 'plugins',
        title: 'Plugins',
        blurb: 'Installed plugins, approvals and their settings',
      },
      {
        id: 'registry',
        title: 'Plugin Registry',
        blurb: 'Browse and install plugins, manage registry repositories',
      },
    ],
  },
  {
    title: 'Administration',
    pages: [
      {
        id: 'server',
        title: 'Server',
        blurb: 'Ports, data directory, software updates',
        adminOnly: true,
      },
      {
        id: 'security',
        title: 'Security',
        blurb: 'Claude tool permissions and approved commands',
        adminOnly: true,
      },
      {
        id: 'data',
        title: 'Data',
        blurb: 'Backups and retention',
        adminOnly: true,
      },
      {
        id: 'tls',
        title: 'Secure connection (HTTPS)',
        blurb: 'Certificate, hostnames, upload or regenerate',
        adminOnly: true,
      },
      {
        id: 'users',
        title: 'Users',
        blurb: 'Create and manage user accounts',
        adminOnly: true,
      },
    ],
  },
]

const SUB_PAGES: PageDef[] = GROUPS.flatMap((g) => g.pages)

/**
 * Search index: one row per section, addressed by the
 * `data-settings-anchor` wrapper it renders in. Sidebar search matches
 * page titles/blurbs plus these rows; a section hit jumps to its page
 * and scrolls the section into view with a brief highlight.
 */
const SECTION_INDEX: {
  page: SubPage
  section: string
  anchor: string
  keywords: string
  adminOnly?: boolean
}[] = [
  { page: 'account', section: 'User Info', anchor: 'user-info', keywords: 'username role' },
  { page: 'account', section: 'Password', anchor: 'password', keywords: 'change password' },
  {
    page: 'account',
    section: 'Two-Factor Authentication',
    anchor: 'mfa',
    keywords: '2fa totp mfa authenticator recovery codes',
  },
  {
    page: 'account',
    section: 'Confirmations',
    anchor: 'confirmations',
    keywords: 'backlog confirm warning ask again',
  },
  { page: 'appearance', section: 'Theme', anchor: 'theme', keywords: 'light dark auto' },
  { page: 'appearance', section: 'Accent Color', anchor: 'accent', keywords: 'hue swatch preset' },
  { page: 'appearance', section: 'Font Size', anchor: 'font-size', keywords: 'text scale' },
  {
    page: 'appearance',
    section: 'Density',
    anchor: 'density',
    keywords: 'compact comfortable spacing',
  },
  { page: 'appearance', section: 'Motion', anchor: 'motion', keywords: 'animation reduced' },
  {
    page: 'sounds',
    section: 'Master',
    anchor: 'sounds-master',
    keywords: 'mute chime notification audio quiet',
  },
  {
    page: 'sounds',
    section: 'Interface',
    anchor: 'sounds-interface',
    keywords: 'click button menu error alert',
  },
  {
    page: 'sounds',
    section: 'Events',
    anchor: 'sounds-events',
    keywords: 'question complete tool limit queue send start',
  },
  {
    page: 'assistant',
    section: 'Speech',
    anchor: 'voice-speech',
    keywords: 'voice assistant speak listen microphone rate pitch language tts stt',
  },
  {
    page: 'assistant',
    section: 'Speakers',
    anchor: 'speakers',
    keywords: 'network speaker audio output wav pcm volume microphone mic wake phrase hub',
    adminOnly: true,
  },
  {
    page: 'assistant',
    section: 'Assistant Model',
    anchor: 'voice-model',
    keywords: 'voice assistant model fast cheap',
  },
  {
    page: 'assistant',
    section: 'Assistant Prompt',
    anchor: 'voice-prompt',
    keywords: 'voice assistant prompt instructions system persona behaviour behavior history',
  },
  {
    page: 'assistant',
    section: 'Pronunciations',
    anchor: 'voice-pronunciations',
    keywords: 'voice pronunciation lexicon phonemes respelling kokoro words say',
  },
  {
    page: 'assistant',
    section: 'Conversation Mirror',
    anchor: 'assistant-mirror',
    keywords: 'voice assistant mirror slack discord email smtp webhook transcript digest',
  },
  {
    page: 'chat',
    section: 'Default Model',
    anchor: 'default-model',
    keywords: 'model effort routing new sessions',
  },
  { page: 'chat', section: 'Caveman Mode', anchor: 'caveman', keywords: 'terse output tokens' },
  {
    page: 'chat',
    section: 'Focus Mode',
    anchor: 'focus-mode',
    keywords: 'interrupt hold held messages other sessions relays quiet',
  },
  {
    page: 'chat',
    section: 'Pre-hatcher Model',
    anchor: 'prehatch',
    keywords: 'research cheapest before message',
  },
  {
    page: 'chat',
    section: 'Link Previews',
    anchor: 'link-previews',
    keywords: 'link preview embed youtube auto-load trusted hosts screenshot unfurl',
  },
  {
    page: 'chat',
    section: 'Agent Memory',
    anchor: 'memory',
    keywords: 'memory notes short-term long-term expire hours forget remember',
  },
  {
    page: 'prompts',
    section: 'System Prompts',
    anchor: 'prompts',
    keywords: 'library import auto-switch pre-hatcher prompt',
  },
  {
    page: 'installed',
    section: 'Installed',
    anchor: 'installed',
    keywords:
      'skill skills marketplace installed groups sources merge requests team memory version publish update assistant presets memory items',
  },
  {
    page: 'browse',
    section: 'Browse',
    anchor: 'browse',
    keywords: 'marketplace browse catalog subscribe install skills assistants presets memory hub',
  },
  {
    page: 'workflows',
    section: 'Workflows',
    anchor: 'workflows',
    keywords: 'steps sequence custom cards projects',
  },
  {
    page: 'variables',
    section: 'Environment Variables',
    anchor: 'env-vars',
    keywords: 'env secrets encrypted lock injected',
  },
  {
    page: 'variables',
    section: 'Agent Variables',
    anchor: 'agent-vars',
    keywords: 'shared key value tools',
  },
  {
    page: 'providers',
    section: 'Model availability & failover',
    anchor: 'model-availability',
    keywords:
      'automatic switch credits quota capacity cooldown hidden disabled accounts equivalent models failures',
  },
  {
    page: 'providers',
    section: 'Connect your AI',
    anchor: 'provider-setup',
    keywords: 'install sign in plan subscription hide toggle visibility model pickers providers',
  },
  {
    page: 'providers',
    section: 'Claude Accounts',
    anchor: 'claude-accounts',
    keywords: 'anthropic oauth login plan usage',
  },
  { page: 'providers', section: 'Claude', anchor: 'claude', keywords: 'cli binary path models' },
  { page: 'providers', section: 'Grok Accounts', anchor: 'grok-accounts', keywords: 'xai login' },
  { page: 'providers', section: 'Grok', anchor: 'grok', keywords: 'cli binary discovery' },
  {
    page: 'providers',
    section: 'Kimi Accounts',
    anchor: 'kimi-accounts',
    keywords: 'moonshot login',
  },
  { page: 'providers', section: 'Kimi', anchor: 'kimi', keywords: 'cli binary api key' },
  {
    page: 'providers',
    section: 'Ollama',
    anchor: 'ollama',
    keywords: 'local remote server pull model',
  },
  {
    page: 'providers',
    section: 'OpenAI-Compatible',
    anchor: 'openai-compat',
    keywords: 'openai compatible vllm llama.cpp lm studio localai tgi sglang api key server',
  },
  { page: 'providers', section: 'Cursor', anchor: 'cursor', keywords: 'cli binary discovery' },
  {
    page: 'providers',
    section: 'Gemini',
    anchor: 'gemini',
    keywords: 'google cli login install models',
  },
  {
    page: 'providers',
    section: 'Codex',
    anchor: 'codex',
    keywords: 'cli binary openai install',
  },
  {
    page: 'providers',
    section: 'Codex Accounts',
    anchor: 'codex-accounts',
    keywords: 'openai chatgpt login',
  },
  {
    page: 'providers',
    section: 'Provider Keep-Alive',
    anchor: 'keepalive',
    keywords: 'token stale ping login',
  },
  {
    page: 'mcp',
    section: 'MCP Servers',
    anchor: 'mcp',
    keywords: 'stdio http sse oauth tools external',
  },
  {
    page: 'ssh-keys',
    section: 'SSH Keys',
    anchor: 'ssh-keys',
    keywords: 'private public key ed25519 fingerprint authorized_keys vault import generate',
  },
  {
    page: 'remote-access',
    section: 'Remote Access',
    anchor: 'remote-access',
    keywords: 'relay pairing pair device phone laptop internet tunnel connect qr',
  },
  {
    page: 'external-access',
    section: 'External Access',
    anchor: 'external-access',
    keywords: 'oauth client credentials secret token mcp api integration external rotate revoke',
  },
  {
    page: 'teams',
    section: 'Teams',
    anchor: 'teams',
    keywords:
      'team of servers coworkers link invite join approve verification code members owner admin marketplace listing public',
  },
  {
    page: 'requests',
    section: 'Requests',
    anchor: 'requests',
    keywords:
      'marketplace requests inbox waiting install update join sign in approve decline confirm website action history',
  },
  {
    page: 'website-account',
    section: 'Website Account',
    anchor: 'website-account',
    keywords:
      'websites sign in login website code approve browser key skills assistant team peckboard.com hub session end trusted direct changes live connection activity log',
  },
  {
    page: 'plugins',
    section: 'Installed Plugins',
    anchor: 'plugins',
    keywords: 'wasm approve enable remove settings',
  },
  {
    page: 'registry',
    section: 'Plugin Registry',
    anchor: 'registry',
    keywords: 'browse install repositories templates',
  },
  {
    page: 'server',
    section: 'Server',
    anchor: 'server-info',
    keywords: 'port https data directory',
  },
  {
    page: 'server',
    section: 'Software Update',
    anchor: 'software-update',
    keywords: 'upgrade release restart version',
  },
  {
    page: 'security',
    section: 'Agent Sandbox',
    anchor: 'agent-sandbox',
    keywords: 'landlock sandbox secrets data directory isolation sudo',
  },
  {
    page: 'security',
    section: 'Agent Tool Permissions',
    anchor: 'agent-permissions',
    keywords: 'bypass gate dangerously skip enforced approval command claude agent',
  },
  {
    page: 'security',
    section: 'Approved Commands',
    anchor: 'approved-commands',
    keywords: 'always approve run command revoke',
  },
  { page: 'data', section: 'Backup', anchor: 'backup', keywords: 'download snapshot scheduled' },
  {
    page: 'data',
    section: 'Retention',
    anchor: 'retention',
    keywords: 'cleanup sweep age sessions events reports',
  },
  {
    page: 'data',
    section: 'Database',
    anchor: 'database',
    keywords: 'cleanup compact vacuum size check integrity leftover expired',
  },
  {
    page: 'tls',
    section: 'TLS / HTTPS',
    anchor: 'tls',
    keywords: 'certificate pem self-signed hostname',
  },
  {
    page: 'users',
    section: 'Users',
    anchor: 'users',
    keywords: 'accounts admin create delete password reset',
  },
]

/** 16×16 stroke icons for the section rail — one per sub-page, in the
 *  house inline-SVG style (see the app rail buttons). */
const NAV_ICON_PATHS: Record<SubPage, ReactNode> = {
  'ssh-keys': (
    <>
      <circle cx="5" cy="10" r="2.75" />
      <path d="M6.95 8.05 13 2m-1.5 1.5L13 5M9.5 5.5 11 7" />
    </>
  ),
  'remote-access': (
    <>
      <circle cx="8" cy="8" r="5.5" />
      <path d="M2.5 8h11M8 2.5c1.6 1.6 2.25 3.4 2.25 5.5S9.6 11.9 8 13.5M8 2.5C6.4 4.1 5.75 5.9 5.75 8S6.4 11.9 8 13.5" />
    </>
  ),
  'external-access': (
    <>
      <path d="M9.5 2.5h4v4M13.5 2.5 7.5 8.5" />
      <path d="M11.5 9.5v3a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1h3" />
    </>
  ),
  account: (
    <>
      <circle cx="8" cy="5.25" r="2.75" />
      <path d="M3 13.5a5 5 0 0 1 10 0" />
    </>
  ),
  appearance: (
    <>
      <rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1" />
      <rect x="9" y="2.5" width="4.5" height="4.5" rx="1" />
      <rect x="2.5" y="9" width="4.5" height="4.5" rx="1" />
      <rect x="9" y="9" width="4.5" height="4.5" rx="1" />
    </>
  ),
  sounds: (
    <>
      <path d="M2.5 6.5h2L7.5 4v8L4.5 9.5h-2z" />
      <path d="M10 6.2a2.4 2.4 0 0 1 0 3.6M11.8 4.6a4.4 4.4 0 0 1 0 6.8" />
    </>
  ),
  assistant: (
    <>
      <rect x="5.75" y="1.75" width="4.5" height="7.5" rx="2.25" />
      <path d="M3.5 7.5a4.5 4.5 0 0 0 9 0M8 12v2.25M5.75 14.25h4.5" />
    </>
  ),
  chat: (
    <path d="M13.5 8.5a2 2 0 0 1-2 2H7l-3 3v-3h-.5a2 2 0 0 1-2-2v-4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2z" />
  ),
  prompts: <path d="M3 4h10M3 8h10M3 12h6" />,
  workflows: (
    <>
      <circle cx="4" cy="4" r="1.8" />
      <circle cx="12" cy="8" r="1.8" />
      <circle cx="4" cy="12" r="1.8" />
      <path d="M5.8 4H9a2 2 0 0 1 2 2v.2M5.8 12H9a2 2 0 0 0 2-2v-.2" />
    </>
  ),
  variables: (
    <path d="M6 2.5c-1.5 0-2 .8-2 2v2c0 .8-.7 1.5-1.5 1.5.8 0 1.5.7 1.5 1.5v2c0 1.2.5 2 2 2M10 2.5c1.5 0 2 .8 2 2v2c0 .8.7 1.5 1.5 1.5-.8 0-1.5.7-1.5 1.5v2c0 1.2-.5 2-2 2" />
  ),
  providers: <path d="M6 2v3M10 2v3M4.5 5h7v2.5a3.5 3.5 0 0 1-7 0zM8 11v3" />,
  mcp: (
    <>
      <rect x="2.5" y="3" width="11" height="4" rx="1" />
      <rect x="2.5" y="9" width="11" height="4" rx="1" />
      <path d="M5 5h.01M5 11h.01" />
    </>
  ),
  plugins: (
    <>
      <rect x="2.5" y="2.5" width="11" height="11" rx="2" />
      <path d="M8 5.5v5M5.5 8h5" />
    </>
  ),
  teams: (
    <>
      <rect x="1.75" y="2.5" width="5" height="4" rx="1" />
      <rect x="9.25" y="2.5" width="5" height="4" rx="1" />
      <rect x="5.5" y="10" width="5" height="4" rx="1" />
      <path d="M4.25 6.5v1.75h7.5V6.5M8 8.25V10" />
    </>
  ),
  'website-account': (
    <>
      <rect x="2" y="3" width="12" height="10" rx="1.5" />
      <path d="M2 6h12M6.5 9.5l1.25 1.25L10 8.5" />
    </>
  ),
  registry: (
    <>
      <path d="M8 2.5 13.5 5v6L8 13.5 2.5 11V5z" />
      <path d="M2.5 5 8 7.5 13.5 5M8 7.5v6" />
    </>
  ),
  server: (
    <>
      <rect x="2.5" y="6" width="11" height="4.5" rx="1" />
      <path d="M4.5 6 6 3.5h4L11.5 6M11.25 8.25h.01" />
    </>
  ),
  requests: (
    <>
      <path d="M2.5 9.5 4 3.5h8l1.5 6v3a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1z" />
      <path d="M2.5 9.5h3.25l.75 1.5h3l.75-1.5h3.25" />
    </>
  ),
  browse: (
    <>
      <rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1" />
      <rect x="9" y="2.5" width="4.5" height="4.5" rx="1" />
      <rect x="2.5" y="9" width="4.5" height="4.5" rx="1" />
      <circle cx="11.25" cy="11.25" r="1.9" />
      <path d="m12.6 12.6 1.15 1.15" />
    </>
  ),
  installed: (
    <>
      <path d="M4 2.5h6.5L12 4v9.5H4z" />
      <path d="m6 8.5 1.5 1.5L10.25 7" />
    </>
  ),
  security: (
    <>
      <path d="M8 2.5 13 4.5v3.5c0 3.1-2.1 5-5 5.5-2.9-.5-5-2.4-5-5.5V4.5z" />
      <path d="M6 8l1.5 1.5L10.5 6.5" />
    </>
  ),
  data: (
    <>
      <ellipse cx="8" cy="4" rx="5" ry="1.75" />
      <path d="M3 4v8c0 .97 2.24 1.75 5 1.75s5-.78 5-1.75V4M3 8c0 .97 2.24 1.75 5 1.75S13 8.97 13 8" />
    </>
  ),
  tls: (
    <>
      <rect x="3.5" y="7" width="9" height="6.5" rx="1.5" />
      <path d="M5.5 7V4.75a2.5 2.5 0 0 1 5 0V7M8 9.5v1.75" />
    </>
  ),
  users: (
    <>
      <circle cx="6" cy="5" r="2.5" />
      <path d="M2 13.5v-.75a4 4 0 0 1 8 0v.75M10.5 2.7a2.5 2.5 0 0 1 0 4.6M14 13.5v-.75a4 4 0 0 0-2.5-3.7" />
    </>
  ),
}

function NavIcon({ id }: { id: SubPage }) {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      {NAV_ICON_PATHS[id]}
    </svg>
  )
}

function renderSoundRows(
  kinds: readonly SoundKind[],
  soundPrefs: SoundPrefs,
  setSoundPrefs: (prefs: SoundPrefs) => void,
) {
  return (
    <div className="settings-info-grid">
      {kinds.map((kind) => (
        <div key={kind} className="settings-sound-row">
          <div className="settings-row settings-row-toggle">
            <label className="settings-sound-toggle">
              <input
                type="checkbox"
                checked={soundPrefs[kind]}
                data-testid={`sounds-toggle-${kind}`}
                onChange={(e) => {
                  const next = { ...soundPrefs, [kind]: e.target.checked }
                  setSoundPrefs(next)
                  saveSoundPrefs(next)
                }}
              />
              <span className="settings-label">{SOUND_META[kind].label}</span>
            </label>
            <button
              type="button"
              className="btn-secondary btn-sm settings-sound-preview"
              data-testid={`sounds-preview-${kind}`}
              onClick={() => previewSound(kind)}
            >
              Preview
            </button>
          </div>
          <p className="form-hint settings-sound-hint">{SOUND_META[kind].hint}</p>
        </div>
      ))}
    </div>
  )
}

interface Props {
  onBack: () => void
  /** Sub-page id to open on mount (from the `/settings/<id>` URL or a
   *  legacy deep link); unknown ids fall back to the default page. */
  initialSubPage?: string | null
}

export default function SettingsPage({ onBack, initialSubPage = null }: Props) {
  const user = useAuthStore((s) => s.user)
  const setMfaEnabled = useAuthStore((s) => s.setMfaEnabled)
  const isAdmin = user?.role === 'admin'
  const visibleSubPages = SUB_PAGES.filter((p) => isAdmin || !p.adminOnly)
  // Desktop lands straight on Account — the sidebar is persistent there,
  // so an empty hub pane would be dead space. Mobile keeps the hub list
  // (`null`), which the nav rail renders as tappable cards.
  const [subPage, setSubPageRaw] = useState<SubPage | null>(() => {
    // Old pages moved into Marketplace: `skills` → Installed (Browse for the
    // peckboard.com `?subscribe=<name>` link), `websites` → Website account.
    const wanted = legacyPage(initialSubPage)
    // Unknown ids AND admin-only ids out of this user's reach both fall
    // through to the default, so a bad deep link never shows a dead pane.
    const known = visibleSubPages.some((p) => p.id === wanted)
    const initial = known ? (wanted as SubPage) : null
    if (!initial && new URLSearchParams(window.location.search).has('subscribe')) return 'browse'
    return initial ?? (window.matchMedia('(min-width: 769px)').matches ? 'account' : null)
  })
  const isMobile = useMediaQuery('(max-width: 768px)')
  // A non-admin must not land on — or stay on — an admin-only sub-page, even
  // through the `initialSubPage` deep link. Everything below renders off
  // `activeSubPage`, so an out-of-reach id falls back to the hub.
  const activeSubPage = visibleSubPages.some((p) => p.id === subPage) ? subPage : null

  /** Navigate to a sub-page, keeping the URL in sync (`/settings/<id>`)
   *  so refresh, back/forward and copied links restore the page. App.tsx
   *  re-parses the URL on popstate and remounts this component. */
  const setSubPage = (id: SubPage | null) => {
    setSubPageRaw(id)
    const path = id ? `/settings/${id}` : '/settings'
    if (window.location.pathname !== path) history.pushState(null, '', path)
  }

  // Sidebar search over pages and their sections.
  const [query, setQuery] = useState('')
  const [flashAnchor, setFlashAnchor] = useState<string | null>(null)
  // Account → Change Password opens the same self-mode modal as the user menu.
  const [showChangePassword, setShowChangePassword] = useState(false)
  const [showMfaSetup, setShowMfaSetup] = useState(false)
  const [showMfaDisable, setShowMfaDisable] = useState(false)
  const [showMfaRegen, setShowMfaRegen] = useState(false)

  useEffect(() => {
    // Legacy entry paths (`/plugins`, `/plugin-registry`, `/plugin-settings`,
    // `/users`, `/settings/voice`) keep working as bookmarks but canonicalize
    // to `/settings/<id>` once mounted, so the address bar shows the real URL.
    // `/settings/skills` and `/settings/websites` moved into Marketplace; their
    // query (`?subscribe=`, `?tab=`, `?code=`) carries over.
    const legacy = [
      '/plugins',
      '/plugin-registry',
      '/plugin-settings',
      '/users',
      '/settings/voice',
      '/settings/skills',
      '/settings/websites',
    ]
    if (legacy.includes(window.location.pathname) && activeSubPage) {
      history.replaceState(null, '', `/settings/${activeSubPage}${window.location.search}`)
    }
    // Mount-only: canonicalization applies to the URL the page was opened on.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useEffect(() => {
    if (!flashAnchor) return
    // The target page may not have committed yet when the jump comes from
    // a search hit — retry across a few frames until the anchor exists.
    let tries = 0
    let raf = 0
    const attempt = () => {
      const el = document.querySelector(`[data-settings-anchor="${flashAnchor}"]`)
      if (el) {
        el.scrollIntoView({ block: 'start' })
        el.classList.add('settings-section-flash')
      } else if (tries++ < 10) {
        raf = requestAnimationFrame(attempt)
      }
    }
    raf = requestAnimationFrame(attempt)
    const t = setTimeout(() => {
      document
        .querySelector(`[data-settings-anchor="${flashAnchor}"]`)
        ?.classList.remove('settings-section-flash')
      setFlashAnchor(null)
    }, 1600)
    return () => {
      cancelAnimationFrame(raf)
      clearTimeout(t)
    }
  }, [flashAnchor])

  const q = query.trim().toLowerCase()
  const sectionsFor = (page: SubPage) =>
    SECTION_INDEX.filter((s) => s.page === page && (isAdmin || !s.adminOnly))
  const sectionMatches = (s: { section: string; keywords: string }) =>
    (s.section + ' ' + s.keywords).toLowerCase().includes(q)
  const pageMatches = (p: PageDef) =>
    q === '' ||
    p.title.toLowerCase().includes(q) ||
    p.blurb.toLowerCase().includes(q) ||
    sectionsFor(p.id).some(sectionMatches)
  const matchedSections = (p: PageDef) => (q === '' ? [] : sectionsFor(p.id).filter(sectionMatches))
  /** Groups filtered to what this user may see and what the query matches. */
  const visibleGroups = GROUPS.map((g) => ({
    title: g.title,
    pages: g.pages.filter((p) => (isAdmin || !p.adminOnly) && pageMatches(p)),
  })).filter((g) => g.pages.length > 0)
  /** A section hit jumps to the page, then scrolls + flashes the section. */
  const openSection = (page: SubPage, anchor: string) => {
    setSubPage(page)
    setFlashAnchor(anchor)
    setQuery('')
  }
  const openFirstMatch = () => {
    const first = visibleGroups[0]?.pages[0]
    if (!first) return
    const sections = matchedSections(first)
    if (sections.length > 0) openSection(sections[0].page, sections[0].anchor)
    else {
      setSubPage(first.id)
      setQuery('')
    }
  }
  const [theme, setTheme] = useState<Theme>(getStoredTheme)
  const [hue, setHue] = useState<number>(getStoredHue)
  const [fontSize, setFontSizeState] = useState<FontSize>(getStoredFontSize)
  const [density, setDensityState] = useState<Density>(getStoredDensity)
  const [motion, setMotionState] = useState<MotionPref>(getStoredMotion)
  const [soundPrefs, setSoundPrefs] = useState<SoundPrefs>(loadSoundPrefs)
  const skipBacklogConfirm = useUiStore((s) => s.skipBacklogConfirm)
  const setSkipBacklogConfirm = useUiStore((s) => s.setSkipBacklogConfirm)
  const [serverConfig, setServerConfig] = useState<ServerConfig | null>(null)
  const [caveman, setCaveman] = useState<string>('off')
  const [focusMode, setFocusMode] = useState<boolean>(true)
  const [bypassPermissions, setBypassPermissions] = useState<boolean>(false)
  // Enforced → Bypass is a host-wide loosening of the permission gate, so it
  // goes through a confirm. The other direction (back to Enforced) is safe
  // and stays a single click.
  const [confirmBypass, setConfirmBypass] = useState(false)
  const [preHatchModel, setPreHatchModel] = useState<string>('')
  const models = useResourcesStore((s) => s.models)
  const fetchModels = useResourcesStore((s) => s.fetchModels)
  const defaultModel = useResourcesStore((s) => s.defaultModel)
  const fetchDefaultModel = useResourcesStore((s) => s.fetchDefaultModel)
  const setDefaultModelLocal = useResourcesStore((s) => s.setDefaultModelLocal)
  const [providerVisibility, setProviderVisibility] = useState<ProviderInfo[]>([])
  const [providerPrompts, setProviderPrompts] = useState<Record<string, ProviderPrompt>>({})
  const [backupStatus, setBackupStatus] = useState<BackupStatus | null>(null)
  // One inline save error at a time, tagged with the section that owns the
  // control. A failed PUT reverts the control and parks the reason here.
  const [saveError, setSaveError] = useState<{ scope: string; message: string } | null>(null)

  useEffect(() => {
    authedFetch('/api/config')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: ServerConfig | null) => {
        if (data) setServerConfig(data)
      })
      .catch(() => {})
  }, [])

  useEffect(() => {
    authedFetch('/api/settings/caveman')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { level?: string } | null) => {
        if (data?.level) setCaveman(data.level)
      })
      .catch(() => {})
  }, [])

  useEffect(() => {
    authedFetch('/api/settings/focus-mode')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { enabled?: boolean } | null) => {
        if (typeof data?.enabled === 'boolean') setFocusMode(data.enabled)
      })
      .catch(() => {})
  }, [])

  useEffect(() => {
    // Admin-only route (it reads the host-wide permission gate), and the
    // only consumer is the Server sub-page plus its nav badge — both hidden
    // from non-admins.
    if (!isAdmin) return
    authedFetch('/api/settings/tool-permissions')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { bypass?: boolean } | null) => {
        if (typeof data?.bypass === 'boolean') setBypassPermissions(data.bypass)
      })
      .catch(() => {})
  }, [isAdmin])
  // Everything the websites and teams ask of this server, for the Requests
  // badge: read once here, then kept live by the `marketplace-requests` WS
  // event (store/ws.ts feeds the store directly).
  const waitingRequests = useMarketplaceStore((s) => waitingItems(s).length)
  const loadRequests = useMarketplaceStore((s) => s.load)
  useEffect(() => {
    if (!isAdmin) return
    void loadRequests()
  }, [isAdmin, loadRequests])

  useEffect(() => {
    fetchModels()
  }, [fetchModels])

  useEffect(() => {
    fetchDefaultModel()
  }, [fetchDefaultModel])

  useEffect(() => {
    authedFetch('/api/settings/pre-hatcher')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { model?: string } | null) => {
        if (typeof data?.model === 'string') setPreHatchModel(data.model)
      })
      .catch(() => {})
  }, [])

  useEffect(() => {
    const load = () => {
      authedFetch('/api/settings/providers')
        .then((res) => (res.ok ? res.json() : null))
        .then((data: { providers?: ProviderInfo[] } | null) => {
          if (data?.providers) setProviderVisibility(data.providers)
        })
        .catch(() => {})
    }
    load()
    // A provider turned on from the setup panel adds its sections below.
    window.addEventListener('peckboard:plugin-approval', load)
    return () => window.removeEventListener('peckboard:plugin-approval', load)
  }, [])

  useEffect(() => {
    // Admin-only route: a provider's base prompt steers every user's agents.
    if (!isAdmin) return
    authedFetch('/api/settings/provider-prompts')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: ProviderPrompt[] | null) => {
        if (Array.isArray(data))
          setProviderPrompts(Object.fromEntries(data.map((e) => [e.provider, e])))
      })
      .catch(() => {})
  }, [isAdmin])

  useEffect(() => {
    if (user?.role !== 'admin') return
    authedFetch('/api/admin/backup/status')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: BackupStatus | null) => {
        if (data) setBackupStatus(data)
      })
      .catch(() => {})
  }, [user])
  /**
   * PUT one settings value, rejecting with a readable message on any
   * non-2xx or network failure. Callers revert their optimistic state in
   * the rejection handler — a save the server refused must never be left
   * on screen as if it stuck.
   */
  const putSetting = async (url: string, body: unknown, fallback: string): Promise<void> => {
    let res: Response
    try {
      res = await authedFetch(url, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      })
    } catch {
      throw new Error(`${fallback}: network error`)
    }
    if (!res.ok) {
      const data = (await res.json().catch(() => null)) as { error?: unknown } | null
      const detail = typeof data?.error === 'string' ? data.error : `HTTP ${res.status}`
      throw new Error(`${fallback}: ${detail}`)
    }
  }

  const changeCaveman = (level: string) => {
    const prev = caveman
    setCaveman(level)
    setSaveError(null)
    void putSetting('/api/settings/caveman', { level }, 'Could not save caveman mode').catch(
      (e: Error) => {
        setCaveman(prev)
        setSaveError({ scope: 'caveman', message: e.message })
      },
    )
  }

  const changeFocusMode = (enabled: boolean) => {
    const prev = focusMode
    setFocusMode(enabled)
    setSaveError(null)
    void putSetting('/api/settings/focus-mode', { enabled }, 'Could not save focus mode').catch(
      (e: Error) => {
        setFocusMode(prev)
        setSaveError({ scope: 'focus-mode', message: e.message })
      },
    )
  }
  const changeBypassPermissions = (bypass: boolean) => {
    const prev = bypassPermissions
    setBypassPermissions(bypass)
    setSaveError(null)
    void putSetting(
      '/api/settings/tool-permissions',
      { bypass },
      'Could not save permission mode',
    ).catch((e: Error) => {
      setBypassPermissions(prev)
      setSaveError({ scope: 'tool-permissions', message: e.message })
    })
  }

  const changePreHatchModel = (model: string) => {
    const prev = preHatchModel
    setPreHatchModel(model)
    setSaveError(null)
    void putSetting(
      '/api/settings/pre-hatcher',
      { model },
      'Could not save pre-hatcher model',
    ).catch((e: Error) => {
      setPreHatchModel(prev)
      setSaveError({ scope: 'prehatch', message: e.message })
    })
  }

  const changeDefaultModel = (model: string) => {
    const prev = defaultModel
    setDefaultModelLocal(model)
    setSaveError(null)
    void putSetting('/api/settings/default-model', { model }, 'Could not save default model').catch(
      (e: Error) => {
        setDefaultModelLocal(prev)
        setSaveError({ scope: 'default-model', message: e.message })
      },
    )
  }
  const changeTheme = (t: Theme) => {
    setTheme(t)
    localStorage.setItem(THEME_KEY, t)
    applyTheme(t)
  }

  const changeHue = (newHue: number) => {
    setHue(newHue)
    localStorage.setItem(HUE_KEY, String(newHue))
    applyHue(newHue)
  }

  const changeFontSize = (size: FontSize) => {
    setFontSizeState(size)
    setFontSize(size)
  }

  const changeDensity = (d: Density) => {
    setDensityState(d)
    setDensity(d)
  }

  const changeMotion = (m: MotionPref) => {
    setMotionState(m)
    setMotion(m)
  }

  const toggleProvider = (id: string, hidden: boolean) => {
    setSaveError(null)
    // `providerVisibility` is only ever set from a server read, so a failed
    // PUT leaves the checkbox showing the server's state on re-render.
    void putSetting(`/api/settings/providers/${id}`, { hidden }, 'Could not update provider')
      .then(() => {
        authedFetch('/api/settings/providers')
          .then((r) => (r.ok ? r.json() : null))
          .then((data: { providers?: ProviderInfo[] } | null) => {
            if (data?.providers) setProviderVisibility(data.providers)
          })
          .catch(() => {})
        void useProviderSetupStore.getState().load()
        fetchModels()
      })
      .catch((e: Error) => setSaveError({ scope: 'providers', message: e.message }))
  }

  const downloadBackup = async () => {
    try {
      const res = await authedFetch('/api/admin/backup')
      if (!res.ok) return
      const blob = await res.blob()
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      a.download = `peckboard-backup-${Date.now()}.tar.gz`
      document.body.appendChild(a)
      a.click()
      document.body.removeChild(a)
      URL.revokeObjectURL(url)
    } catch {
      // silently ignore
    }
  }

  const current = visibleSubPages.find((p) => p.id === activeSubPage)

  return (
    <div className="settings-page" data-testid="settings-page" data-sub={activeSubPage ?? 'none'}>
      <div className="settings-page-header">
        <button
          type="button"
          className="btn-secondary settings-back"
          onClick={() => (activeSubPage && isMobile ? setSubPage(null) : onBack())}
        >
          ← Back
        </button>
        <div className="settings-page-heading">
          <h2>{current ? `Settings · ${current.title}` : 'Settings'}</h2>
          {current && <p className="settings-page-blurb">{current.blurb}</p>}
        </div>
      </div>

      <div className="settings-content">
        {activeSubPage === 'account' && (
          <>
            <section className="settings-section" data-settings-anchor="user-info">
              <h3>User Info</h3>
              {user && (
                <div className="settings-info-grid">
                  <div className="settings-row">
                    <span className="settings-label">Username</span>
                    <span>{user.username}</span>
                  </div>
                  <div className="settings-row">
                    <span className="settings-label">Role</span>
                    <span>{user.role}</span>
                  </div>
                </div>
              )}
            </section>

            <section className="settings-section" data-settings-anchor="password">
              <h3>Password</h3>
              <p className="form-hint">Change the password you sign in with.</p>
              <div className="settings-row">
                <button
                  type="button"
                  className="btn-secondary"
                  data-testid="account-change-password"
                  onClick={() => setShowChangePassword(true)}
                >
                  Change password
                </button>
              </div>
            </section>

            <section
              className="settings-section"
              data-settings-anchor="mfa"
              data-testid="mfa-section"
            >
              <h3>Two-Factor Authentication</h3>
              <p className="form-hint">
                {user?.mfa_enabled
                  ? 'An authenticator app is required after your password.'
                  : 'Add an authenticator app so a stolen password is not enough to sign in.'}
              </p>
              <div className="settings-row" style={{ gap: 8, flexWrap: 'wrap' }}>
                {user?.mfa_enabled ? (
                  <>
                    <button
                      type="button"
                      className="btn-secondary"
                      data-testid="mfa-regen"
                      onClick={() => setShowMfaRegen(true)}
                    >
                      Regenerate recovery codes
                    </button>
                    <button
                      type="button"
                      className="btn-danger"
                      data-testid="mfa-disable"
                      onClick={() => setShowMfaDisable(true)}
                    >
                      Disable 2FA
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="btn-secondary"
                    data-testid="mfa-enable"
                    onClick={() => setShowMfaSetup(true)}
                  >
                    Enable 2FA
                  </button>
                )}
              </div>
            </section>
            <section
              className="settings-section"
              data-testid="confirmations-section"
              data-settings-anchor="confirmations"
            >
              <h3>Confirmations</h3>
              <p className="form-hint">
                Moving a card out of Backlog starts a paid worker and locks the card&apos;s
                description and workflow. Re-enable the warning here if you dismissed it with
                &ldquo;Don&apos;t ask again&rdquo;.
              </p>
              <div className="settings-info-grid">
                <label className="settings-row settings-row-toggle">
                  <input
                    type="checkbox"
                    checked={!skipBacklogConfirm}
                    data-testid="backlog-confirm-toggle"
                    onChange={(e) => setSkipBacklogConfirm(!e.target.checked)}
                  />
                  <span className="settings-label">
                    Confirm before starting work on a Backlog card
                  </span>
                </label>
              </div>
            </section>
          </>
        )}

        {activeSubPage === 'appearance' && (
          <>
            <section className="settings-section" data-settings-anchor="theme">
              <h3>Theme</h3>
              <div className="theme-toggle">
                {(['light', 'dark', 'auto'] as Theme[]).map((t) => (
                  <button
                    key={t}
                    className={`theme-btn ${theme === t ? 'active' : ''}`}
                    onClick={() => changeTheme(t)}
                  >
                    {t.charAt(0).toUpperCase() + t.slice(1)}
                  </button>
                ))}
              </div>
            </section>

            <section
              className="settings-section"
              data-testid="accent-section"
              data-settings-anchor="accent"
            >
              <h3>Accent Color</h3>
              <p className="form-hint">
                Colors buttons, links, focus rings and the running-agent glow. Pick a preset or dial
                in any hue.
              </p>
              <div className="accent-swatches" role="group" aria-label="Accent presets">
                {ACCENT_PRESETS.map((p) => (
                  <button
                    key={p.name}
                    type="button"
                    className={`accent-swatch ${hue === p.hue ? 'active' : ''}`}
                    style={{ backgroundColor: `hsl(${p.hue}, 72%, 50%)` }}
                    title={p.name}
                    aria-label={`${p.name} accent`}
                    aria-pressed={hue === p.hue}
                    data-testid={`accent-swatch-${p.hue}`}
                    onClick={() => changeHue(p.hue)}
                  />
                ))}
              </div>
              <div className="settings-hue">
                <input
                  aria-label="Accent hue"
                  type="range"
                  min={0}
                  max={360}
                  value={hue}
                  onChange={(e) => changeHue(parseInt(e.target.value, 10))}
                  className="hue-slider"
                />
                <span className="hue-value">{hue}</span>
                <span
                  className="hue-preview"
                  style={{ backgroundColor: `hsl(${hue}, 72%, 50%)` }}
                />
              </div>
            </section>

            <section
              className="settings-section"
              data-testid="font-size-section"
              data-settings-anchor="font-size"
            >
              <h3>Font Size</h3>
              <p className="form-hint">
                Scales all interface text. Default follows your browser&apos;s setting.
              </p>
              <div className="theme-toggle">
                {FONT_SIZES.map((f) => (
                  <button
                    key={f.id}
                    className={`theme-btn ${fontSize === f.id ? 'active' : ''}`}
                    data-testid={`font-size-${f.id}`}
                    onClick={() => changeFontSize(f.id)}
                  >
                    {f.label}
                  </button>
                ))}
              </div>
            </section>

            <section
              className="settings-section"
              data-testid="density-section"
              data-settings-anchor="density"
            >
              <h3>Density</h3>
              <p className="form-hint">
                Compact tightens spacing in chat, lists and settings to fit more on screen.
              </p>
              <div className="theme-toggle">
                {(['comfortable', 'compact'] as Density[]).map((d) => (
                  <button
                    key={d}
                    className={`theme-btn ${density === d ? 'active' : ''}`}
                    data-testid={`density-${d}`}
                    onClick={() => changeDensity(d)}
                  >
                    {d === 'comfortable' ? 'Comfortable' : 'Compact'}
                  </button>
                ))}
              </div>
            </section>

            <section
              className="settings-section"
              data-testid="motion-section"
              data-settings-anchor="motion"
            >
              <h3>Motion</h3>
              <p className="form-hint">
                Reduced collapses animations and transitions; anything signalled only by motion
                keeps a static indicator instead. System follows your OS preference.
              </p>
              <div className="theme-toggle">
                {(['system', 'reduced'] as MotionPref[]).map((m) => (
                  <button
                    key={m}
                    className={`theme-btn ${motion === m ? 'active' : ''}`}
                    data-testid={`motion-${m}`}
                    onClick={() => changeMotion(m)}
                  >
                    {m === 'system' ? 'System' : 'Reduced'}
                  </button>
                ))}
              </div>
            </section>
          </>
        )}

        {activeSubPage === 'sounds' && (
          <>
            <section
              className="settings-section"
              data-testid="sounds-master-section"
              data-settings-anchor="sounds-master"
            >
              <h3>Sounds</h3>
              <p className="form-hint">
                Clicks, errors, and soft chimes for board events. Frequent agent ones (tool calls,
                send, run start, queue) start off. Preview always plays so you can hear a sample
                before turning one on.
              </p>
              <div className="settings-info-grid">
                <label className="settings-row settings-row-toggle">
                  <input
                    type="checkbox"
                    checked={soundPrefs.enabled}
                    data-testid="sounds-master"
                    onChange={(e) => {
                      const next = { ...soundPrefs, enabled: e.target.checked }
                      setSoundPrefs(next)
                      saveSoundPrefs(next)
                    }}
                  />
                  <span className="settings-label">Enable sounds</span>
                </label>
              </div>
            </section>

            <section
              className="settings-section"
              data-testid="sounds-interface-section"
              data-settings-anchor="sounds-interface"
            >
              <h3>Interface</h3>
              {renderSoundRows(INTERFACE_SOUND_KINDS, soundPrefs, setSoundPrefs)}
            </section>

            <section
              className="settings-section"
              data-testid="sounds-events-section"
              data-settings-anchor="sounds-events"
            >
              <h3>Events</h3>
              {renderSoundRows(EVENT_SOUND_KINDS, soundPrefs, setSoundPrefs)}
            </section>
          </>
        )}

        {activeSubPage === 'chat' && (
          <>
            <section
              className="settings-section"
              data-testid="default-model-section"
              data-settings-anchor="default-model"
            >
              <h3>Default Model</h3>
              <p className="form-hint">
                Preselected for new sessions, cards, and reviews, and used for anything dispatched
                without an explicit model. Until one is chosen, PeckBoard routes by effort
                (low→Haiku, medium→Sonnet, high→Opus, higher→Fable).
              </p>
              <ModelPicker
                value={defaultModel}
                onChange={changeDefaultModel}
                models={models}
                defaultLabel="None — route by effort"
                ariaLabel="Default model"
                testId="default-model"
                emptyHint="Loading models…"
                onOpen={fetchModels}
              />
              {saveError?.scope === 'default-model' && (
                <p className="form-error" role="alert" data-testid="settings-error-default-model">
                  {saveError.message}
                </p>
              )}
            </section>
            <section
              className="settings-section"
              data-testid="caveman-section"
              data-settings-anchor="caveman"
            >
              <h3>Caveman Mode</h3>
              <p className="form-hint">
                Terse agent replies in chat sessions — cuts output tokens (roughly 65% at Full)
                while keeping code and technical content exact. Workers are always terse. Applies
                from each session&apos;s next message.
              </p>
              <div className="theme-toggle">
                {['off', 'lite', 'full'].map((l) => (
                  <button
                    key={l}
                    className={`theme-btn ${caveman === l ? 'active' : ''}`}
                    onClick={() => changeCaveman(l)}
                  >
                    {l.charAt(0).toUpperCase() + l.slice(1)}
                  </button>
                ))}
              </div>
              {saveError?.scope === 'caveman' && (
                <p className="form-error" role="alert" data-testid="settings-error-caveman">
                  {saveError.message}
                </p>
              )}
            </section>
            <section
              className="settings-section"
              data-testid="focus-mode-section"
              data-settings-anchor="focus-mode"
            >
              <h3>Focus Mode</h3>
              <p className="form-hint">
                While you are talking to a chat, messages other sessions send it wait instead of
                interrupting. They arrive when you pause, as their own message, or right away with
                Show now. The Assistant always keeps to one topic at a time.
              </p>
              <div className="theme-toggle">
                {[
                  { on: true, label: 'On' },
                  { on: false, label: 'Off' },
                ].map(({ on, label }) => (
                  <button
                    key={label}
                    className={`theme-btn ${focusMode === on ? 'active' : ''}`}
                    data-testid={`focus-mode-${on ? 'on' : 'off'}`}
                    aria-pressed={focusMode === on}
                    onClick={() => changeFocusMode(on)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              {saveError?.scope === 'focus-mode' && (
                <p className="form-error" role="alert" data-testid="settings-error-focus-mode">
                  {saveError.message}
                </p>
              )}
            </section>

            <section
              className="settings-section"
              data-testid="prehatch-section"
              data-settings-anchor="prehatch"
            >
              <h3>Pre-hatcher Model</h3>
              <p className="form-hint">
                The model the pre-hatcher plugin researches on before a chat message reaches the
                main model. Auto uses the session provider&apos;s cheapest priced model. Applies
                from the next message.
              </p>
              <ModelPicker
                value={preHatchModel}
                onChange={changePreHatchModel}
                models={models}
                defaultLabel="Auto — provider's cheapest model"
                ariaLabel="Pre-hatcher model"
                testId="prehatch-model"
                emptyHint="Loading models…"
                onOpen={fetchModels}
              />
              {saveError?.scope === 'prehatch' && (
                <p className="form-error" role="alert" data-testid="settings-error-prehatch">
                  {saveError.message}
                </p>
              )}
            </section>
            <LinkPreviewSettingsSection isAdmin={isAdmin} />
            {isAdmin && <MemorySettingsSection />}
          </>
        )}

        {activeSubPage === 'assistant' && (
          <>
            <VoiceSettingsSection />
            {isAdmin && <AssistantMirrorSection />}
            {isAdmin && <PushNotificationsSection />}
          </>
        )}

        {activeSubPage === 'providers' && (
          <>
            <ModelAvailabilitySection isAdmin={isAdmin} />
            {isAdmin && (
              <section className="settings-section" data-settings-anchor="provider-setup">
                <h3>Connect your AI</h3>
                <p className="form-hint">
                  Set up the AI tools PeckBoard works through and sign in with your account. Hidden
                  ones stay connected but leave the model pickers.
                </p>
                <ProviderSetupPanel
                  visibility={{
                    hidden: Object.fromEntries(
                      providerVisibility.map((p) => [p.id, p.hidden === true]),
                    ),
                    onToggle: toggleProvider,
                  }}
                />
                {saveError?.scope === 'providers' && (
                  <p className="form-error" role="alert" data-testid="settings-error-providers">
                    {saveError.message}
                  </p>
                )}
              </section>
            )}

            {providerVisibility
              .filter((p) => p.hidden !== true)
              .map((p) => (
                <div key={p.id}>
                  {p.id === 'claude' && (
                    <div data-settings-anchor="claude-accounts">
                      <ClaudeAccountsSection />
                    </div>
                  )}
                  {p.id === 'grok' && (
                    <div data-settings-anchor="grok-accounts">
                      <GrokAccountsSection />
                    </div>
                  )}
                  {p.id === 'kimi' && (
                    <div data-settings-anchor="kimi-accounts">
                      <KimiAccountsSection />
                    </div>
                  )}
                  {p.id === 'codex' && (
                    <div data-settings-anchor="codex-accounts">
                      <CodexAccountsSection />
                    </div>
                  )}
                  {p.id !== 'mock' && (
                    <section
                      className="settings-section"
                      data-testid={`${p.id}-settings-section`}
                      data-settings-anchor={p.id}
                    >
                      <h3>{p.display_name}</h3>
                      {p.id === 'ollama' && (
                        <p className="form-hint">
                          Local and remote Ollama servers. Models on the default server appear under
                          their bare name; models on additional named servers appear as model@server
                          (e.g. qwen2.5-coder@gpu-box).
                        </p>
                      )}
                      {p.id === 'openai-compat' && (
                        <p className="form-hint">
                          Any server that speaks the OpenAI Chat Completions API — vLLM, llama.cpp
                          server, LM Studio, LocalAI, TGI, SGLang. Models on additional named
                          servers appear as model@server (e.g. Qwen/Qwen3-32B@gpu-box).
                        </p>
                      )}
                      <PluginSettingsForm pluginId={p.id} />
                      {p.id === 'ollama' && <OllamaPullModel />}
                      {isAdmin && providerPrompts[p.id] && (
                        <ProviderBasePrompt
                          key={providerPrompts[p.id].override ?? ''}
                          entry={providerPrompts[p.id]}
                          onChange={(entry) =>
                            setProviderPrompts((prev) => ({ ...prev, [entry.provider]: entry }))
                          }
                        />
                      )}
                      {isAdmin && <ProviderModelTiers providerId={p.id} onSaved={fetchModels} />}
                    </section>
                  )}
                </div>
              ))}
            <section
              className="settings-section"
              data-testid="keepalive-section"
              data-settings-anchor="keepalive"
            >
              <h3>Provider Keep-Alive</h3>
              {serverConfig ? (
                <>
                  <p className="form-hint">
                    {formatInterval(serverConfig.keep_alive_hours)} Each provider login — the host
                    default and every account — is pinged with a throwaway message so its token
                    doesn&apos;t go stale.
                  </p>
                  {serverConfig.keepalive_last_runs.length === 0 ? (
                    <p className="settings-loading">
                      No login has been kept alive yet this session.
                    </p>
                  ) : (
                    <div className="settings-info-grid">
                      {serverConfig.keepalive_last_runs.map((r) => (
                        <div
                          className="settings-row"
                          key={`${r.provider}:${r.account_id ?? 'default'}`}
                        >
                          <span className="settings-label">{r.label}</span>
                          <span>{formatWhen(r.at)}</span>
                        </div>
                      ))}
                    </div>
                  )}
                </>
              ) : (
                <p className="settings-loading">Loading keep-alive status...</p>
              )}
            </section>
          </>
        )}

        {activeSubPage === 'server' && (
          <>
            <section className="settings-section" data-settings-anchor="server-info">
              <h3>Server</h3>
              {serverConfig ? (
                <div className="settings-info-grid">
                  <div className="settings-row">
                    <span className="settings-label">HTTP Port</span>
                    <span>{serverConfig.port}</span>
                  </div>
                  <div className="settings-row">
                    <span className="settings-label">HTTPS Port</span>
                    <span>{serverConfig.https_port}</span>
                  </div>
                  <div className="settings-row">
                    <span className="settings-label">Data Directory</span>
                    <span>{serverConfig.data_dir}</span>
                  </div>
                </div>
              ) : (
                <p className="settings-loading">Loading server config...</p>
              )}
            </section>

            <div data-settings-anchor="software-update">
              <SoftwareUpdate />
            </div>
          </>
        )}

        {activeSubPage === 'security' && (
          <>
            <AgentSandboxSection />
            <section
              className="settings-section"
              data-testid="tool-permissions-section"
              data-settings-anchor="agent-permissions"
            >
              <h3>Agent Tool Permissions</h3>
              <p className="form-hint">
                Enforced (default) runs agent sessions under PeckBoard&apos;s permission gate: tool
                calls are checked server-side, file access outside the project folder is denied, the
                terminal tool stays blocked, and running a command in a chat session asks you first.
                Bypass drops all of that host-wide, for every provider — Claude CLI sessions get
                --dangerously-skip-permissions, and run_command stops asking. The command gate takes
                effect immediately; the CLI gate applies to newly spawned agent processes.
              </p>
              <div className="theme-toggle">
                <button
                  className={`theme-btn ${!bypassPermissions ? 'active' : ''}`}
                  onClick={() => changeBypassPermissions(false)}
                  data-testid="tool-permissions-enforced"
                >
                  Enforced
                </button>
                <button
                  className={`theme-btn ${bypassPermissions ? 'active' : ''}`}
                  onClick={() =>
                    bypassPermissions ? changeBypassPermissions(true) : setConfirmBypass(true)
                  }
                  data-testid="tool-permissions-bypass"
                >
                  Bypass
                </button>
              </div>
              {saveError?.scope === 'tool-permissions' && (
                <p
                  className="form-error"
                  role="alert"
                  data-testid="settings-error-tool-permissions"
                >
                  {saveError.message}
                </p>
              )}
            </section>

            {confirmBypass && (
              <ConfirmDialog
                testId="tool-permissions-bypass-confirm"
                danger
                title="Turn off the permission gate for this host?"
                message="Every chat session runs commands without asking you first, and newly spawned Claude agents run with --dangerously-skip-permissions: tool calls are no longer checked server-side, file reads and writes outside the project folder are allowed, and the terminal tool is unblocked. It applies to every provider, every project, and every user on this host until someone sets it back to Enforced."
                confirmLabel="Bypass permissions"
                cancelLabel="Keep enforced"
                onConfirm={() => {
                  setConfirmBypass(false)
                  changeBypassPermissions(true)
                }}
                onCancel={() => setConfirmBypass(false)}
              />
            )}

            <div data-settings-anchor="approved-commands">
              <ApprovedCommandsSection />
            </div>
          </>
        )}

        {activeSubPage === 'data' && (
          <>
            <section
              className="settings-section"
              data-testid="backup-section"
              data-settings-anchor="backup"
            >
              <h3>Backup</h3>
              <p className="form-hint">
                Download a consistent snapshot of your database, config, reports, attachments, and
                plugins.
              </p>
              <div className="settings-row">
                <button
                  type="button"
                  className="btn-secondary"
                  data-testid="backup-download-btn"
                  onClick={downloadBackup}
                >
                  Download backup
                </button>
              </div>
              {backupStatus?.scheduled && (
                <p className="form-hint">
                  Scheduled: every {backupStatus.intervalHours}h → {backupStatus.dir} (keep{' '}
                  {backupStatus.retention})
                </p>
              )}
            </section>

            <div data-settings-anchor="retention">
              <RetentionSettingsSection />
            </div>
            <div data-settings-anchor="database">
              <DatabaseMaintenanceSection />
            </div>
          </>
        )}

        {activeSubPage === 'tls' && (
          <div data-settings-anchor="tls">
            <TlsSettingsSection />
          </div>
        )}
        {activeSubPage === 'mcp' && (
          <div data-settings-anchor="mcp">
            <McpServersSection />
          </div>
        )}
        {activeSubPage === 'ssh-keys' && (
          <div data-settings-anchor="ssh-keys">
            <SshKeysSection />
          </div>
        )}
        {activeSubPage === 'remote-access' && (
          <div data-settings-anchor="remote-access">
            <RemoteAccessSection />
          </div>
        )}
        {activeSubPage === 'external-access' && (
          <div data-settings-anchor="external-access">
            <ExternalAccessSection />
          </div>
        )}
        {activeSubPage === 'requests' && (
          <div data-settings-anchor="requests">
            <MarketplaceRequests />
          </div>
        )}
        {activeSubPage === 'teams' && (
          <div data-settings-anchor="teams">
            <TeamsSection onOpenRequests={() => setSubPage('requests')} />
          </div>
        )}
        {activeSubPage === 'website-account' && (
          <div data-settings-anchor="website-account">
            <WebsiteAccount />
          </div>
        )}
        {activeSubPage === 'variables' && (
          <>
            <div data-settings-anchor="env-vars">
              <EnvVarsSection />
            </div>
            <div data-settings-anchor="agent-vars">
              <AgentVarsSection />
            </div>
          </>
        )}
        {activeSubPage === 'plugins' && (
          <div data-settings-anchor="plugins">
            <PluginsSection onBrowseRegistry={() => setSubPage('registry')} />
          </div>
        )}
        {activeSubPage === 'registry' && (
          <div data-settings-anchor="registry">
            <PluginRegistryPanel />
          </div>
        )}
        {activeSubPage === 'prompts' && (
          <div data-settings-anchor="prompts">
            <SystemPromptsSection />
          </div>
        )}
        {activeSubPage === 'browse' && (
          <div data-settings-anchor="browse">
            <MarketplaceBrowse initialType={browseType()} initialName={subscribeName()} />
          </div>
        )}
        {activeSubPage === 'installed' && (
          <div data-settings-anchor="installed">
            <MarketplaceInstalled initialView={installedView()} />
          </div>
        )}
        {activeSubPage === 'workflows' && (
          <div data-settings-anchor="workflows">
            <CustomWorkflowsSection />
          </div>
        )}
        {activeSubPage === 'users' && (
          <div data-settings-anchor="users">
            <UserManagement />
          </div>
        )}
      </div>

      <nav className="settings-nav" aria-label="Settings sections">
        <div className="settings-search">
          <input
            type="search"
            className="settings-search-input"
            placeholder="Search settings"
            aria-label="Search settings"
            data-testid="settings-search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') setQuery('')
              if (e.key === 'Enter') openFirstMatch()
            }}
          />
        </div>
        {visibleGroups.map((g) => (
          <div className="settings-nav-group" key={g.title ?? 'top'}>
            {g.title && <div className="settings-nav-group-title">{g.title}</div>}
            {g.pages.map((p) => (
              <div className="settings-nav-entry" key={p.id}>
                <button
                  type="button"
                  className="settings-nav-item"
                  data-testid={`settings-nav-${p.id}`}
                  aria-current={activeSubPage === p.id ? 'true' : undefined}
                  onClick={() => setSubPage(p.id)}
                >
                  <span className="settings-nav-icon">
                    <NavIcon id={p.id} />
                  </span>
                  <span className="settings-nav-title">
                    {p.title}
                    {p.id === 'security' && bypassPermissions && (
                      <span className="settings-nav-badge" data-testid="settings-bypass-badge">
                        Tool permissions bypassed
                      </span>
                    )}
                    {p.id === 'requests' && waitingRequests > 0 && (
                      <span
                        className="settings-nav-badge settings-nav-badge-count"
                        data-testid="settings-requests-badge"
                        title="Requests waiting for you"
                      >
                        {waitingRequests}
                      </span>
                    )}
                  </span>
                  <span className="settings-nav-blurb">{p.blurb}</span>
                  <span className="settings-nav-chevron" aria-hidden>
                    ›
                  </span>
                </button>
                {q !== '' &&
                  matchedSections(p).map((s) => (
                    <button
                      type="button"
                      className="settings-nav-subitem"
                      key={s.anchor}
                      data-testid={`settings-search-hit-${s.anchor}`}
                      onClick={() => openSection(s.page, s.anchor)}
                    >
                      {s.section}
                    </button>
                  ))}
              </div>
            ))}
          </div>
        ))}
        {q !== '' && visibleGroups.length === 0 && (
          <p className="settings-nav-empty" data-testid="settings-search-empty">
            No settings match &ldquo;{query}&rdquo;
          </p>
        )}
      </nav>

      {showChangePassword && (
        <ChangePasswordModal mode={{ kind: 'self' }} onClose={() => setShowChangePassword(false)} />
      )}
      {showMfaSetup && (
        <MfaSetupModal
          onClose={() => setShowMfaSetup(false)}
          onEnabled={() => setMfaEnabled(true)}
        />
      )}
      {showMfaDisable && (
        <MfaActionModal
          title="Disable Two-Factor Auth"
          message="You'll only need your password to sign in after this."
          confirmLabel="Disable 2FA"
          danger
          onClose={() => setShowMfaDisable(false)}
          onSubmit={async (password, method, code) => {
            const res = await authedFetch('/api/auth/mfa/disable', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ password, method, code }),
            })
            if (!res.ok) {
              const err = await res.json().catch(() => ({ error: 'Failed to disable' }))
              throw new Error(err.error || 'Failed to disable')
            }
            setMfaEnabled(false)
          }}
        />
      )}
      {showMfaRegen && (
        <MfaActionModal
          title="Regenerate Recovery Codes"
          message="Previous recovery codes will stop working."
          confirmLabel="Regenerate"
          onClose={() => setShowMfaRegen(false)}
          onSubmit={async (password, method, code) => {
            const res = await authedFetch('/api/auth/mfa/recovery/regenerate', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ password, method, code }),
            })
            const data = await res.json().catch(() => ({ error: 'Failed' }))
            if (!res.ok) throw new Error(data.error || 'Failed')
            return data.recovery_codes as string[]
          }}
        />
      )}
    </div>
  )
}
