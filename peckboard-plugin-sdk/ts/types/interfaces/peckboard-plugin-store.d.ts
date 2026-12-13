declare module 'peckboard:plugin/store@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function storePut(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function storeGet(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function storeList(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function storeDelete(input: string): string;
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function storePutIfAbsent(input: string): string;
}
