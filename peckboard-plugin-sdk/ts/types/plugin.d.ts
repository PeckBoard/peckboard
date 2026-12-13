/// <reference path="./interfaces/peckboard-plugin-browser-runs.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-cards.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-exec.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-files.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-http.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-log.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-models.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-paths.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-projects.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-questions.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-scope.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-sessions-control.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-sessions-orchestrate.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-sessions-read.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-sessions-write.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-settings.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-ssh-keys.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-ssh.d.ts" />
/// <reference path="./interfaces/peckboard-plugin-store.d.ts" />
declare module 'peckboard:plugin/plugin@1.0.0' {
  export type * as PeckboardPluginBrowserRuns100 from 'peckboard:plugin/browser-runs@1.0.0'; // import peckboard:plugin/browser-runs@1.0.0
  export type * as PeckboardPluginCards100 from 'peckboard:plugin/cards@1.0.0'; // import peckboard:plugin/cards@1.0.0
  export type * as PeckboardPluginExec100 from 'peckboard:plugin/exec@1.0.0'; // import peckboard:plugin/exec@1.0.0
  export type * as PeckboardPluginFiles100 from 'peckboard:plugin/files@1.0.0'; // import peckboard:plugin/files@1.0.0
  export type * as PeckboardPluginHttp100 from 'peckboard:plugin/http@1.0.0'; // import peckboard:plugin/http@1.0.0
  export type * as PeckboardPluginLog100 from 'peckboard:plugin/log@1.0.0'; // import peckboard:plugin/log@1.0.0
  export type * as PeckboardPluginModels100 from 'peckboard:plugin/models@1.0.0'; // import peckboard:plugin/models@1.0.0
  export type * as PeckboardPluginPaths100 from 'peckboard:plugin/paths@1.0.0'; // import peckboard:plugin/paths@1.0.0
  export type * as PeckboardPluginProjects100 from 'peckboard:plugin/projects@1.0.0'; // import peckboard:plugin/projects@1.0.0
  export type * as PeckboardPluginQuestions100 from 'peckboard:plugin/questions@1.0.0'; // import peckboard:plugin/questions@1.0.0
  export type * as PeckboardPluginScope100 from 'peckboard:plugin/scope@1.0.0'; // import peckboard:plugin/scope@1.0.0
  export type * as PeckboardPluginSessionsControl100 from 'peckboard:plugin/sessions-control@1.0.0'; // import peckboard:plugin/sessions-control@1.0.0
  export type * as PeckboardPluginSessionsOrchestrate100 from 'peckboard:plugin/sessions-orchestrate@1.0.0'; // import peckboard:plugin/sessions-orchestrate@1.0.0
  export type * as PeckboardPluginSessionsRead100 from 'peckboard:plugin/sessions-read@1.0.0'; // import peckboard:plugin/sessions-read@1.0.0
  export type * as PeckboardPluginSessionsWrite100 from 'peckboard:plugin/sessions-write@1.0.0'; // import peckboard:plugin/sessions-write@1.0.0
  export type * as PeckboardPluginSettings100 from 'peckboard:plugin/settings@1.0.0'; // import peckboard:plugin/settings@1.0.0
  export type * as PeckboardPluginSshKeys100 from 'peckboard:plugin/ssh-keys@1.0.0'; // import peckboard:plugin/ssh-keys@1.0.0
  export type * as PeckboardPluginSsh100 from 'peckboard:plugin/ssh@1.0.0'; // import peckboard:plugin/ssh@1.0.0
  export type * as PeckboardPluginStore100 from 'peckboard:plugin/store@1.0.0'; // import peckboard:plugin/store@1.0.0
  /**
  * Called once per instance, before its first `handle`.
  *
  * @throws {string} To return the error of the result, throw it, or an `Error` that has it as its `payload`.
  */
  export function setup(): void;
  /**
  * One hook delivery. `payload` and the success value are JSON.
  *
  * @throws {string} To return the error of the result, throw it, or an `Error` that has it as its `payload`.
  */
  export function handle(hook: string, payload: string): string;
  /**
  * Called before an idle instance is dropped at unload (best effort).
  */
  export function shutdown(): void;
  export type Result<T, E> = { tag: 'ok', val: T } | { tag: 'err', val: E };
}
