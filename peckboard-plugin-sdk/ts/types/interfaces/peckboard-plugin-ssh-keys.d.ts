declare module 'peckboard:plugin/ssh-keys@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function sshKeyList(input: string): string;
}
