// `URLSearchParams` for engines without one (QuickJS): `peck-plugin-build`
// injects it for the free identifier `URLSearchParams` when it builds with
// the QuickJS backend. WHATWG implementation from `whatwg-url`, without its
// URL parser (and so without the large IDNA tables `URL` needs).
import wrapper from "whatwg-url/lib/URLSearchParams.js";

const g = { Array, Object, Promise, String, TypeError };
wrapper.install(g, ["Window"]);

export default g.URLSearchParams;
