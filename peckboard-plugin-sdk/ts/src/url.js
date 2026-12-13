// `URL` for engines without one (QuickJS): `peck-plugin-build` injects it for
// the free identifier `URL` when it builds with the QuickJS backend. WHATWG
// implementation from `whatwg-url` (adds about 4 MB to a QuickJS component,
// mostly IDNA tables). Its `searchParams` are instances of whatwg-url's own
// `URLSearchParams` class, not of the separately injected global.
import { URL } from "whatwg-url";

export default URL;
