import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DIST_DIR = path.join(__dirname, "dist");
const PORT = Number(process.env.PORT || 4173);
const HOST = process.env.HOST || "127.0.0.1";

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
};

const server = http.createServer((req, res) => {
  const rawUrl = (req.url || "/").split("?")[0];
  let cleanPath = "/";
  try {
    cleanPath = path.posix.normalize(decodeURIComponent(rawUrl));
  } catch {
    res.writeHead(400, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("Bad request");
    return;
  }

  let fsPath = path.join(DIST_DIR, cleanPath);
  if (!fsPath.startsWith(DIST_DIR)) {
    res.writeHead(403, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("Forbidden");
    return;
  }

  if (fs.existsSync(fsPath) && fs.statSync(fsPath).isDirectory()) {
    if (!rawUrl.endsWith("/")) {
      res.writeHead(301, { Location: `${rawUrl}/` });
      res.end();
      return;
    }
    fsPath = path.join(fsPath, "index.html");
  }

  if (!fs.existsSync(fsPath) || !fs.statSync(fsPath).isFile()) {
    const notFound = path.join(DIST_DIR, "404.html");
    if (fs.existsSync(notFound)) {
      res.writeHead(404, { "Content-Type": "text/html; charset=utf-8" });
      res.end(fs.readFileSync(notFound));
      return;
    }
    res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("Not found");
    return;
  }

  const ext = path.extname(fsPath).toLowerCase();
  res.writeHead(200, {
    "Content-Type": MIME[ext] || "application/octet-stream",
    "Cache-Control": "no-cache",
  });
  fs.createReadStream(fsPath).pipe(res);
});

server.listen(PORT, HOST, () => {
  console.log(`cowsh wiki serving ${DIST_DIR} at http://${HOST}:${PORT}/`);
});
