// duckdb.bgpkit.com: serves the bgpkit DuckDB extension repository from R2.
//
// DuckDB resolves repository_url to this host, reads the signing keys from
// /.well-known/duckdb-extension-repo.json, then fetches
// /<duckdb-version>/<platform>/bgpkit.duckdb_extension.gz. The Worker maps the
// request path straight onto the bucket key and never lists anything.

const IMMUTABLE = "public, max-age=31536000, immutable";
const SHORT = "public, max-age=300";

export default {
  async fetch(request, env) {
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("method not allowed\n", { status: 405 });
    }

    const url = new URL(request.url);
    const key = decodeURIComponent(url.pathname).replace(/^\/+/, "");
    if (key === "" || key.endsWith("/") || key.includes("..")) {
      return new Response("not found\n", { status: 404 });
    }

    const object = await env.BUCKET.get(key);
    if (object === null) {
      return new Response("not found\n", { status: 404 });
    }

    const headers = new Headers();
    object.writeHttpMetadata(headers);
    if (!headers.has("content-type")) {
      headers.set("content-type", key.endsWith(".json") ? "application/json" : "application/octet-stream");
    }
    headers.set("etag", object.httpEtag);
    headers.set("cache-control", key.startsWith(".well-known/") ? SHORT : IMMUTABLE);

    return new Response(request.method === "HEAD" ? null : object.body, {
      status: 200,
      headers,
    });
  },
};
