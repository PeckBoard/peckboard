declare module 'peckboard:plugin/scope@1.0.0' {
  /**
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function callerScope(input: string): string;
  /**
   * The plugin's own effective network grant, read-only (input ignored):
   * `{hosts, origins, loopback, lan, exec_network, network_programs,
   * all_programs_network}`. `hosts`: granted host patterns. `origins`: the
   * current values of the granted `origin_settings` and every origin
   * listed in the granted `origin_list_settings`, as
   * `scheme://host:port` (unticked settings and entries that are not
   * http(s) origins left out). `exec_network`: capability `exec-network`
   * is granted. `network_programs`: granted `exec` programs that may open
   * connections. `all_programs_network`: every program may (the manifest
   * names no `exec.network_programs`). A plugin without a grant gets
   * empty lists and `false`. Use it to bind programs such as `curl`, which
   * the guard does not see, to the same targets as `http-request`.
   *
   * @throws {Error & { payload: string }} The error of the result, as the `payload` of the thrown error.
   */
  export function grantedNetwork(input: string): string;
}
