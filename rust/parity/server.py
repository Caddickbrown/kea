#!/usr/bin/env python3
"""Server parity: runs Kea.Web (C#) and kea-web (Rust) side by side, each on its own copy of
the same seeded library, sends both the same requests, and lists every difference in status,
headers, bodies and the files they leave behind (jobs.json, .kea-meta.json).

usage: python3 -I rust/parity/server.py --cs-dir <published Kea.Web with wwwroot> [--lan-ip IP]

Outbound traffic is sent to a closed proxy port, so no job can reach a real site.
"""
import argparse, copy, hashlib, http.client, io, json, os, re, shutil, socket, subprocess, sys, tempfile, time, uuid, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
RUST = os.path.dirname(HERE)
IMAGES = os.path.join(HERE, "fixtures", "images")

# Expected differences, matched against the request label, with the reason.
KNOWN = {
    r"submit mangago link": "new: the Rust server accepts mangago.me links; C# refused every non-Webtoons link",
    r"submit mixed bad links": "the message for an unsupported site now names the supported sites",
    r"submit unparsable json": "the parser's own error text after 'Could not read the request:' differs",
    r"submit wrong number type": "the parser's own error text after 'Could not read the request:' differs",
}
NETWORK_ERROR = "<network error>"
# C# reports progress through Progress<T>, which runs its callback later on the thread pool, so
# the downloader's last "done!" can land after the job has finished and overwrite the summary.
# The Rust server keeps the summary. Counted and listed, then compared as the summary.
CS_DONE_RACE = []


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def make_cbz(path, files):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for f in files:
            z.write(os.path.join(IMAGES, f), os.path.basename(f))


def seed(lib):
    os.makedirs(os.path.join(lib, "Some Comic"))
    with open(os.path.join(lib, "Some Comic", "(1) First.pdf"), "wb") as f:
        f.write(b"%PDF-1.4 fake 0123456789")
    with open(os.path.join(lib, "Some Comic", ".kea-meta.json"), "w") as f:
        f.write('{\n  "url": "https://www.webtoons.com/en/action/x/list?title_no=1",\n  "format": "cbz",\n  "comicFolders": true,\n'
                '  "chapterFolders": false,\n  "lastChapter": 3,\n  "recheckIntervalDays": 0,\n  "lastCheckedAt": null\n}')
    packed = os.path.join(lib, "Packed")
    os.makedirs(packed)
    make_cbz(os.path.join(packed, "(10) ten.cbz"), ["02-baseline.jpg"])
    make_cbz(os.path.join(packed, "(2) two.cbz"), ["09-wide.jpg", "01-baseline.jpg"])
    make_cbz(os.path.join(packed, "Packed.cbz"), ["01-baseline.jpg"])
    sorted_dir = os.path.join(lib, "Sorted")
    os.makedirs(os.path.join(sorted_dir, "sub folder"))
    for n in ["(10) b.pdf", "(2) a.pdf", "(1) c.cbz", "Ep9", "ep10", ".hidden", "Ünï.pdf", "日本.cbz", "a&b+c.png"]:
        with open(os.path.join(sorted_dir, n), "w") as f:
            f.write(n * 3)
    state = os.path.join(lib, ".kea-state")
    os.makedirs(state)
    t = "2026-11-20T10:00:00.1234567+00:00"
    req = {"urls": ["https://www.webtoons.com/en/action/x/list?title_no=1"], "format": "cbz", "start": 1, "comicFolders": True, "chapterFolders": False}
    view = {"id": "", "status": "", "statusText": "", "progress": 1, "comics": ["x"], "format": "cbz", "start": 1, "createdAt": t,
            "startedAt": t, "finishedAt": "2026-11-20T10:05:00+00:00", "succeeded": 1, "failed": 0,
            "chapters": [{"comic": "x", "chapterNumber": 1, "name": "Ep 1 <b>&amp;</b> é", "file": "Some Comic/(1) First.pdf"}]}
    jobs = []
    for i, (status, text) in enumerate([("completed", "done, 1 chapter(s) saved"), ("failed", "done with errors: 1 saved, 1 failed"), ("cancelled", "cancelled")]):
        v = copy.deepcopy(view)
        v.update(id=f"0000000{i}-0000-4000-8000-000000000000", status=status, statusText=text, createdAt=f"2026-11-2{i}T10:00:00.5+00:00")
        if status == "failed":
            v["chapters"].append({"comic": "x", "chapterNumber": 2, "name": "Two", "error": "1 of 3 images failed in chapter 2. (boom)"})
            v["failed"] = 1
            v["end"] = 9
        jobs.append({"request": req, "view": v})
    # One that was running when the server stopped: it must come back queued and run again.
    v = copy.deepcopy(view)
    v.update(id="00000009-0000-4000-8000-000000000000", status="running", statusText="downloading image 3 of 9", progress=0.25,
             createdAt="2026-11-28T10:00:00+00:00", chapters=[], succeeded=0, failed=0)
    del v["finishedAt"]
    jobs.append({"request": req, "view": v})
    with open(os.path.join(state, "jobs.json"), "w") as f:
        json.dump(jobs, f, indent=2)


class Server:
    def __init__(self, name, cmd, cwd, env, port, host):
        self.name, self.port, self.host = name, port, host
        self.log = open(os.path.join(os.path.dirname(env["KEA_LIBRARYPATH"]), f"{name}.log"), "w")
        self.proc = subprocess.Popen(cmd, cwd=cwd, env=env, stdout=self.log, stderr=subprocess.STDOUT)
        for _ in range(200):
            try:
                if self.request("GET", "/api/health")[0] == 200:
                    return
            except OSError:
                time.sleep(0.1)
        raise SystemExit(f"{name} did not start; see {self.log.name}")

    def request(self, method, path, body=None, headers=None, host=None):
        c = http.client.HTTPConnection(host or "127.0.0.1", self.port, timeout=20)
        c.request(method, path, body=body, headers=headers or {})
        r = c.getresponse()
        data = r.read()
        hs = {k.lower(): v for k, v in r.getheaders()}
        c.close()
        return r.status, hs, data

    def stop(self):
        self.proc.terminate()
        try:
            self.proc.wait(10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        self.log.close()


def start_pair(args, tmp, tag, extra_env):
    base = os.path.join(tmp, tag)
    libs = {}
    servers = {}
    for name in ["cs", "rs"]:
        lib = os.path.join(base, name, "library")
        os.makedirs(lib)
        seed(lib)
        libs[name] = lib
    # Same mtimes in both copies, so listings can match exactly.
    for root, dirs, files in os.walk(libs["cs"]):
        for n in dirs + files:
            p = os.path.join(root, n)
            st = os.lstat(p)
            q = os.path.join(libs["rs"], os.path.relpath(p, libs["cs"]))
            os.utime(q, ns=(st.st_atime_ns, st.st_mtime_ns), follow_symlinks=False)
    for name in ["cs", "rs"]:
        port = free_port()
        bind = "0.0.0.0" if args.lan_ip else "127.0.0.1"
        env = {
            "PATH": os.environ["PATH"], "HOME": os.environ.get("HOME", "/tmp"),
            "KEA_LIBRARYPATH": libs[name], "ASPNETCORE_URLS": f"http://{bind}:{port}",
            "HTTP_PROXY": "http://127.0.0.1:9", "HTTPS_PROXY": "http://127.0.0.1:9", "http_proxy": "http://127.0.0.1:9", "https_proxy": "http://127.0.0.1:9",
            "DOTNET_ROOT": os.environ.get("DOTNET_ROOT", ""), "DOTNET_CLI_TELEMETRY_OPTOUT": "1", "KEA_LOG": "warn",
            "KEA_WWWROOT": os.path.join(args.cs_dir, "wwwroot"), **extra_env,
        }
        if name == "cs":
            dotnet = os.path.join(os.environ["DOTNET_ROOT"], "dotnet") if os.environ.get("DOTNET_ROOT") else "dotnet"
            servers[name] = Server(name, [dotnet, "Kea.Web.dll"], args.cs_dir, env, port, bind)
        else:
            servers[name] = Server(name, [os.path.join(RUST, "target", "release", "kea-web")], base, env, port, bind)
    return servers, libs


def wait_idle(servers, token=None):
    for s in servers.values():
        for _ in range(300):
            _, _, body = s.request("GET", "/api/jobs", headers={"X-Kea-Token": token} if token else None)
            if not any(j["status"] in ("queued", "running") for j in json.loads(body)):
                break
            time.sleep(0.1)


SEEDED = re.compile(r"0000000\d-0000-4000-8000-000000000000")
# Anything stamped after the run started is "now", which differs between the two servers.
RUN_STARTED = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(time.time() - 5))


def normalise(value, ids):
    """Replaces what legitimately differs run to run: new job ids, their timestamps and
    network error text (each server reports a refused connection in its own words)."""
    if isinstance(value, list):
        return [normalise(v, ids) for v in value]
    if isinstance(value, dict):
        out = {}
        fresh = isinstance(value.get("id"), str) and not SEEDED.fullmatch(value["id"])
        for k, v in value.items():
            if k == "id" and fresh:
                v = ids.setdefault(v, f"<job {len(ids) + 1}>")
            elif k in ("createdAt", "startedAt", "finishedAt", "lastCheckedAt") and isinstance(v, str) and (fresh or v >= RUN_STARTED):
                v = "<time>"
            elif k == "error" and isinstance(v, str) and value.get("name") == "(chapter list)":
                v = NETWORK_ERROR
            else:
                v = normalise(v, ids)
            out[k] = v
        if out.get("statusText") == "done!" and out.get("status") in ("completed", "failed"):
            CS_DONE_RACE.append(out.get("id"))
            ok, bad = out.get("succeeded", 0), out.get("failed", 0)
            out["statusText"] = f"done, {ok} chapter(s) saved" if bad == 0 else f"done with errors: {ok} saved, {bad} failed"
        # A job a worker has already picked up may be "running" by the time the reply is
        # written; that is a race in both servers, not a difference between them.
        if fresh and out.get("status") in ("queued", "running") and not out.get("chapters"):
            out["status"] = out["statusText"] = "<waiting or starting>"
            out.pop("startedAt", None)
        return out
    return value


def body_view(data, headers):
    ct = headers.get("content-type", "")
    if "json" in ct:
        try:
            return ("json", json.loads(data))
        except ValueError:
            return ("text", data.decode("utf-8", "replace"))
    if ct.startswith("text/") and "event-stream" not in ct:
        return ("text", data.decode("utf-8", "replace"))
    if "zip" in ct:
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            return ("zip", [(i.filename, i.CRC, i.file_size) for i in z.infolist()])
    return ("sha256", hashlib.sha256(data).hexdigest(), len(data))


COMPARED_HEADERS = ["content-type", "content-disposition", "content-range", "accept-ranges", "content-length", "set-cookie", "last-modified", "cache-control", "x-accel-buffering", "etag"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cs-dir", required=True)
    ap.add_argument("--lan-ip", help="this machine's LAN address, to check that remote requests are refused")
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()
    tmp = os.path.realpath(tempfile.mkdtemp(prefix="kea-server-parity-"))
    results = []  # (label, same, detail)

    def check(label, servers, method, path, body=None, headers=None, host=None, raw_body=False):
        out = {}
        for name, s in servers.items():
            st, hs, data = s.request(method, path, body, headers, host)
            out[name] = (st, {h: hs.get(h) for h in COMPARED_HEADERS if h in hs}, body_view(data, hs))
        ids_cs, ids_rs = {}, {}
        a = (out["cs"][0], out["cs"][2] if out["cs"][2][0] != "json" else ("json", normalise(out["cs"][2][1], ids_cs)))
        b = (out["rs"][0], out["rs"][2] if out["rs"][2][0] != "json" else ("json", normalise(out["rs"][2][1], ids_rs)))
        results.append((label, a == b, (a, b)))
        ha, hb = dict(out["cs"][1]), dict(out["rs"][1])
        # A chunked reply has no length; both may legitimately differ there.
        for h in ("content-length",):
            if (h in ha) != (h in hb):
                ha.pop(h, None), hb.pop(h, None)
        results.append((label + " headers", ha == hb, (ha, hb)))
        return out

    print("starting both servers (local only, no token) ...")
    servers, libs = start_pair(args, tmp, "open", {})
    try:
        wait_idle(servers)
        check("health", servers, "GET", "/api/health")
        check("config", servers, "GET", "/api/config")
        check("jobs after restart", servers, "GET", "/api/jobs")
        check("job by id", servers, "GET", "/api/jobs/00000001-0000-4000-8000-000000000000")
        check("job bad id", servers, "GET", "/api/jobs/nope")
        check("job unknown id", servers, "GET", f"/api/jobs/{uuid.uuid4()}")
        check("job id without dashes", servers, "GET", "/api/jobs/00000001000040008000000000000000")
        j = {"Content-Type": "application/json"}
        for label, body in [
            ("submit empty object", "{}"), ("submit no links", '{"urls":[]}'), ("submit too many", json.dumps({"urls": ["x"] * 26})),
            ("submit bad format", '{"urls":["https://www.webtoons.com/en/a/b/list?title_no=1"],"format":"tiff"}'),
            ("submit null format", '{"urls":["https://www.webtoons.com/en/a/b/list?title_no=1"],"format":null}'),
            ("submit start zero", '{"urls":["https://www.webtoons.com/en/a/b/list?title_no=1"],"start":0}'),
            ("submit inverted range", '{"urls":["https://www.webtoons.com/en/a/b/list?title_no=1"],"start":5,"end":2}'),
            ("submit only bad webtoons links", json.dumps({"urls": ["", "not a url", "ftp://www.webtoons.com/a/b/c/list?title_no=1", "https://www.webtoons.com/en/a/b/list", "https://www.webtoons.com/en/a/b/ep/viewer?title_no=1", "x" * 100]})),
            ("submit mixed bad links", json.dumps({"urls": ["https://example.com/a", "/rooted"]})),
            ("submit json null", "null"), ("submit unparsable json", "{nope"), ("submit wrong number type", '{"start":"x"}'),
            ("submit null urls", '{"urls":null}'),
        ]:
            check(label, servers, "POST", "/api/jobs", body, j)
        # Only the Rust server takes a Mangago link. Check it, then remove that job again so the
        # two job lists stay comparable.
        out = check("submit mangago link", servers, "POST", "/api/jobs", '{"urls":["https://www.mangago.me/read-manga/jinx/"],"format":"cbz"}', j)
        if out["rs"][0] == 200:
            wait_idle(servers)
            servers["rs"].request("DELETE", f"/api/jobs/{out['rs'][2][1]['id']}")
        check("submit no content type", servers, "POST", "/api/jobs", "{}", {})
        check("submit string numbers and odd casing", servers, "POST", "/api/jobs",
              '{"URLS":["https://www.webtoons.com/en/a/b/list?title_no=1","https://m.webtoons.com/en/a/b/list?title_no=1"],"Start":"2","END":"4","format":"PDF file","chapterFolders":false}', j)
        wait_idle(servers)
        check("jobs after a failed run", servers, "GET", "/api/jobs")
        check("cancel finished job", servers, "POST", "/api/jobs/00000000-0000-4000-8000-000000000000/cancel")
        check("delete finished job", servers, "DELETE", "/api/jobs/00000002-0000-4000-8000-000000000000")
        check("delete it again", servers, "DELETE", "/api/jobs/00000002-0000-4000-8000-000000000000")

        for p in ["", "Some%20Comic", "Sorted", "Packed", "Missing", "..%2F", "%2Fetc", "Some%20Comic%2F(1)%20First.pdf", "Sorted%2F..", "SORTED"]:
            check(f"library {p or 'root'}", servers, "GET", f"/api/library?path={p}")
        check("library no path", servers, "GET", "/api/library")
        f = "/api/library/file?path=Some%20Comic%2F(1)%20First.pdf"
        check("file", servers, "GET", f)
        for r in ["bytes=0-1", "bytes=5-", "bytes=-3", "bytes=20-40", "bytes=99-", "bytes=x", "bytes=0-1,4-5"]:
            check(f"file range {r}", servers, "GET", f, headers={"Range": r})
        check("file unicode name", servers, "GET", "/api/library/file?path=Sorted%2F%C3%9Cn%C3%AF.pdf")
        check("file odd name", servers, "GET", "/api/library/file?path=Sorted%2Fa%26b%2Bc.png")
        check("file missing", servers, "GET", "/api/library/file?path=nope")
        check("file outside", servers, "GET", "/api/library/file?path=..%2F..%2Fetc%2Fpasswd")

        check("schedule monthly", servers, "POST", "/api/library/schedule?path=Some%20Comic", '{"intervalDays":30}', j)
        check("schedule bad days", servers, "POST", "/api/library/schedule?path=Some%20Comic", '{"intervalDays":3}', j)
        check("schedule missing folder", servers, "POST", "/api/library/schedule?path=Missing", '{"intervalDays":7}', j)
        check("schedule empty body", servers, "POST", "/api/library/schedule?path=Some%20Comic", "", j)
        check("listing after schedule", servers, "GET", "/api/library?path=Some%20Comic")
        check("recheck missing", servers, "POST", "/api/library/recheck?path=Missing")
        check("merge missing", servers, "POST", "/api/library/merge?path=Missing")
        check("recheck", servers, "POST", "/api/library/recheck?path=Some%20Comic")
        check("merge", servers, "POST", "/api/library/merge?path=Some%20Comic&format=merged-pdf")
        wait_idle(servers)
        check("repack cbz", servers, "POST", "/api/library/repack?path=Packed&format=cbz")
        check("repack pdf", servers, "POST", "/api/library/repack?path=Packed&format=PDF")
        check("repack no cbz", servers, "POST", "/api/library/repack?path=Sorted%2Fsub%20folder")
        check("repack missing", servers, "POST", "/api/library/repack?path=Missing")
        check("delete root", servers, "DELETE", "/api/library?path=")
        check("delete dot-dot", servers, "DELETE", "/api/library?path=Sorted%2F..")
        check("delete outside", servers, "DELETE", "/api/library?path=..%2Fx")
        check("delete file", servers, "DELETE", "/api/library?path=Sorted%2F(2)%20a.pdf")
        check("delete folder", servers, "DELETE", "/api/library?path=Sorted%2Fsub%20folder")
        check("listing after deletes", servers, "GET", "/api/library?path=Sorted")
        check("unknown api route", servers, "GET", "/api/nope")
        check("wrong method", servers, "PUT", "/api/jobs")
        index = servers["cs"].request("GET", "/")[2].decode()
        asset = re.search(r'src="(/assets/[^"]+\.js)"', index).group(1)
        check("static index", servers, "GET", "/")
        check("static asset", servers, "GET", asset)
        check("static favicon", servers, "GET", "/favicon.svg")
        check("static missing", servers, "GET", "/nope.txt")

        # Live events: the first line, then what a new job sends.
        evs = {}
        for name, s in servers.items():
            sock = socket.create_connection(("127.0.0.1", s.port), timeout=5)
            sock.sendall(b"GET /api/events HTTP/1.1\r\nHost: x\r\n\r\n")
            time.sleep(0.3)
            s.request("POST", "/api/jobs", '{"urls":["https://www.webtoons.com/en/a/e/list?title_no=7"]}', j)
            time.sleep(1.5)
            sock.settimeout(1)
            data = b""
            try:
                while True:
                    chunk = sock.recv(65536)
                    if not chunk:
                        break
                    data += chunk
            except socket.timeout:
                pass
            sock.close()
            text = data.decode("utf-8", "replace")
            head, _, rest = text.partition("\r\n\r\n")
            evs[name] = (": connected" in rest, sorted(set(re.findall(r"^event: (\w+)$", rest, re.M))),
                         "content-type: text/event-stream" in head.lower())
        results.append(("event stream", evs["cs"] == evs["rs"], (evs["cs"], evs["rs"])))
        wait_idle(servers)

        # The files each server left behind.
        for rel in [".kea-state/jobs.json", "Some Comic/.kea-meta.json"]:
            a = open(os.path.join(libs["cs"], rel), encoding="utf-8").read()
            b = open(os.path.join(libs["rs"], rel), encoding="utf-8").read()
            na, nb = normalise(json.loads(a), {}), normalise(json.loads(b), {})
            # Same bytes for everything seeded; new jobs compared after normalising.
            results.append((f"file {rel} content", na == nb, (na, nb)))
            same_layout = re.sub(r'"[^"]*"', '""', a) == re.sub(r'"[^"]*"', '""', b)
            results.append((f"file {rel} layout", same_layout, ("C# layout", "Rust layout")))
    finally:
        for s in servers.values():
            s.stop()

    print("starting both servers with an access token ...")
    token = "ab+/cd=="
    servers, libs = start_pair(args, tmp, "token", {"KEA_ACCESSTOKEN": token})
    try:
        wait_idle(servers, token)
        check("token: config", servers, "GET", "/api/config")
        check("token: no token", servers, "GET", "/api/jobs")
        check("token: wrong header", servers, "GET", "/api/jobs", headers={"X-Kea-Token": "nope"})
        check("token: empty header", servers, "GET", "/api/jobs", headers={"X-Kea-Token": "", "Cookie": "kea_token=ab%2B%2Fcd%3D%3D"})
        check("token: right header", servers, "GET", "/api/library?path=Packed", headers={"X-Kea-Token": token})
        check("token: health stays open", servers, "GET", "/api/health")
        check("token: login wrong", servers, "POST", "/api/auth/login", '{"token":"nope"}', {"Content-Type": "application/json"})
        check("token: login missing token", servers, "POST", "/api/auth/login", '{}', {"Content-Type": "application/json"})
        check("token: login right", servers, "POST", "/api/auth/login", json.dumps({"Token": token}), {"Content-Type": "application/json"})
        check("token: cookie works", servers, "GET", "/api/library?path=Packed", headers={"Cookie": "a=1; kea_token=ab%2B%2Fcd%3D%3D"})
        check("token: config with cookie", servers, "GET", "/api/config", headers={"Cookie": "kea_token=ab%2B%2Fcd%3D%3D"})
        check("token: logout", servers, "POST", "/api/auth/logout", headers={"X-Kea-Token": token})
        check("token: static stays open", servers, "GET", "/favicon.svg")
    finally:
        for s in servers.values():
            s.stop()

    print("starting both servers with no token and no anonymous access ...")
    servers, libs = start_pair(args, tmp, "local", {})
    try:
        check("local: login without a token set", servers, "POST", "/api/auth/login", '{"token":"x"}', {"Content-Type": "application/json"})
        if args.lan_ip:
            check("local: remote refused", servers, "GET", "/api/jobs", host=args.lan_ip)
            check("local: remote config", servers, "GET", "/api/config", host=args.lan_ip)
            check("local: remote health", servers, "GET", "/api/health", host=args.lan_ip)
            check("local: forwarded header ignored", servers, "GET", "/api/jobs", headers={"X-Forwarded-For": "127.0.0.1"}, host=args.lan_ip)
    finally:
        for s in servers.values():
            s.stop()
    if args.lan_ip:
        print("starting both servers with anonymous access ...")
        servers, libs = start_pair(args, tmp, "anon", {"KEA_ALLOWANONYMOUS": "true"})
        try:
            check("anonymous: remote allowed", servers, "GET", "/api/library?path=Packed", host=args.lan_ip)
        finally:
            for s in servers.values():
                s.stop()

    diffs = [(l, d) for l, same, d in results if not same]
    known = [(l, d) for l, d in diffs if any(re.fullmatch(k, l) for k in KNOWN)]
    unknown = [(l, d) for l, d in diffs if (l, d) not in known]
    print(f"\ncompared {len(results)} checks ({len(results) // 2} requests and files)")
    for l, d in known:
        print(f"  expected  {l}: {next(KNOWN[k] for k in KNOWN if re.fullmatch(k, l))}")
    for l, (a, b) in unknown:
        print(f"  DIFFERENT {l}\n      C#:   {json.dumps(a, ensure_ascii=False, default=str)[:700]}\n      Rust: {json.dumps(b, ensure_ascii=False, default=str)[:700]}")
    if CS_DONE_RACE:
        print(f"  expected  {len(set(CS_DONE_RACE))} C# job(s) said \"done!\" instead of their summary: a race in the C# progress callback; Rust keeps the summary")
    print(f"\n{len(unknown)} unexplained difference(s), {len(known)} explained")
    if args.keep:
        print("kept in", tmp)
    else:
        shutil.rmtree(tmp, ignore_errors=True)
    sys.exit(1 if unknown else 0)


if __name__ == "__main__":
    main()
