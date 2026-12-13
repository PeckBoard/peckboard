declare module 'peckboard:plugin/ssh@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function sshProbe(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function sshExec(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function sshReadFile(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function sshWriteFile(input: string): string;
}
