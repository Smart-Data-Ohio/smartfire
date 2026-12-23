"""Boots a built server on a copy of a bench/api/seed dataset, for the benchmarks beside it."""
import base64, ctypes, hashlib, hmac, http.client, json, os, platform, shutil, signal, struct, subprocess, sys, tempfile, time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))


def environment():
    """parity/.env.reference: test-only keys."""
    lines = (line.strip() for line in open(os.path.join(ROOT, "parity", ".env.reference")))
    return dict(line.split("=", 1) for line in lines if "=" in line and not line.startswith("#"))


def session_cookie(token):
    """The signed `session_token` cookie for a session of the dataset, under the test-only key."""
    encode = lambda data: base64.b64encode(data.encode()).decode()
    envelope = {"_rails": {"message": encode(json.dumps(token)), "exp": None, "pur": "cookie.session_token"}}
    value = encode(json.dumps(envelope, separators=(",", ":")))
    key = hashlib.pbkdf2_hmac("sha1", environment()["SECRET_KEY_BASE"].encode(), b"signed cookie", 1000, 64)
    return f"{value}--{hmac.new(key, value.encode(), hashlib.sha1).hexdigest()}".replace("=", "%3D").replace("+", "%2B").replace("/", "%2F")


def cycle_counter(pid):
    """A descriptor counting `pid`'s user-mode CPU cycles, threads it starts included, or None where
    the kernel or machine has none. Unlike CPU time, they don't depend on the clock's speed."""
    call = {"x86_64": 298, "aarch64": 241}.get(platform.machine())
    # perf_event_attr: hardware cycles, inherit | exclude_kernel | exclude_hv.
    attributes = struct.pack("=IIQQQQQ", 0, 112, 0, 0, 0, 0, 1 << 1 | 1 << 5 | 1 << 6).ljust(112, b"\0")
    descriptor = call and ctypes.CDLL(None).syscall(call, attributes, pid, -1, -1, 0)
    return descriptor if descriptor and descriptor > 0 else None


class Server:
    def __init__(self, binary, dataset, port):
        self.port = port
        self.work = tempfile.mkdtemp(prefix="smartfire-api-bench-", dir=os.path.dirname(os.path.abspath(dataset)))
        subprocess.run(["cp", "-r", "--reflink=auto", os.path.abspath(dataset), self.work + "/data"], check=True)
        self.info = json.load(open(self.work + "/data/bench.json"))
        env = {k: v for k, v in os.environ.items() if k in ("PATH", "HOME", "LANG", "LD_LIBRARY_PATH", "MALLOC_CONF")}
        env.update(environment(), HTTP_PORT=str(port), TARGET_PORT=str(port + 1), CAMPFIRE_STORAGE_PATH=self.work + "/data",
                   RAILS_LOG_LEVEL="warn", WEB_CONCURRENCY="4", JOB_CONCURRENCY="1")
        self.log = open(self.work + "/server.log", "w")
        self.process = subprocess.Popen([binary, "server"], cwd=self.work, env=env, stdout=self.log, stderr=self.log)
        self.counter = cycle_counter(self.process.pid)

    def __enter__(self):
        client = Client(self.port)
        for _ in range(200):
            try:
                if client.call("GET", "/up")[0] == 200:
                    return self
            except OSError:
                client.conn.close()
            time.sleep(0.1)
        log = open(self.log.name).read()[-2000:]
        self.__exit__()
        sys.exit("The server didn't start: " + log)

    def __exit__(self, *_):
        self.process.send_signal(signal.SIGTERM)
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
        shutil.rmtree(self.work, ignore_errors=True)

    def cpu(self):
        """CPU milliseconds so far, over its threads (/proc/PID/stat only counts 10 ms ticks)."""
        total = 0
        for tid in os.listdir(f"/proc/{self.process.pid}/task"):
            try:
                total += int(open(f"/proc/{self.process.pid}/task/{tid}/schedstat").read().split()[0])
            except (FileNotFoundError, ProcessLookupError):
                pass
        return total / 1e6

    def cycles(self):
        """Millions of user-mode CPU cycles so far (see `cycle_counter`), or NaN."""
        return struct.unpack("Q", os.read(self.counter, 8))[0] / 1e6 if self.counter else float("nan")

    def rss(self):
        return next(int(line.split()[1]) / 1024 for line in open(f"/proc/{self.process.pid}/status") if line.startswith("VmRSS"))


class Client:
    """One kept-alive connection with cookies and the CSRF token."""

    def __init__(self, port, session_token=None):
        self.conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        self.cookies = {}
        self.csrf = None
        if session_token is not None:
            self.cookies["session_token"] = session_token
            status, reply = self.call("GET", "/api/v1/boot")
            if status != 200:
                raise RuntimeError(f"/api/v1/boot answered {status} {reply[:300]}")
            self.csrf = json.loads(reply)["csrfToken"]

    def call(self, method, path, body=None):
        headers = {"Accept": "application/json", "Cookie": "; ".join(f"{k}={v}" for k, v in self.cookies.items()),
                   "User-Agent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36"}
        data = None
        if body is not None:
            data = json.dumps(body)
            headers["Content-Type"] = "application/json"
        if method != "GET" and self.csrf:
            headers["X-CSRF-Token"] = self.csrf
        self.conn.request(method, path, data, headers)
        reply = self.conn.getresponse()
        for value in reply.headers.get_all("Set-Cookie") or []:
            k, v = value.split(";", 1)[0].split("=", 1)
            self.cookies[k] = v
        return reply.status, reply.read()
