declare module 'peckboard:plugin/log@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function log(input: string): string;
}
