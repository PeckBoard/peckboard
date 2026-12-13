declare module 'peckboard:plugin/http@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function httpRequest(input: string): string;
}
