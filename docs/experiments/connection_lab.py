"""Offline experiment. Use python -I -S, OpenSSL CLI and sing-box 1.14.4.

All sockets bind to loopback. No TUN, proxy settings, user profiles or external
servers are used. The JSON config is a reduced fixture, not a live app config.
"""
import argparse
import collections
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import socketserver
import ssl
import statistics
import struct
import sys

GENERATED = None
import subprocess
import tempfile
import threading
import time


HOST = "127.0.0.1"
CASES = ("ok", "slow", "nxdomain", "servfail", "empty", "drop", "slowonly", "bothfail")
NAMES = [case + ".test" for case in CASES]
CODES = (204, 403, 429, 502, 503)
DELAYS = (150, 450, 3800)
MODES = ("explicit", "relay", "bounded", "race")


class FakeDNS(socketserver.BaseRequestHandler):
    """Answer just our synthetic A queries. Never forward a DNS query."""

    def handle(self):
        packet, sock = self.request
        if len(packet) < 13:
            return
        length = packet[12]
        case = packet[13:13 + length].decode("ascii", errors="replace")
        if case not in CASES:
            return
        end = 13 + length + len(b"\x04test\0") + 4
        question = packet[12:end]
        if question.endswith(b"\x04test\0\0\x1c\0\x01"):
            v6 = case in ("onlyv6", "dual")
            answer = (b"\xc0\x0c" + struct.pack("!HHIH", 28, 1, 20, 16)
                      + socket.inet_pton(socket.AF_INET6, "::1")) if v6 else b""
            if v6:
                self.server.counts[case + "-v6"] += 1
            sock.sendto(packet[:2] + struct.pack("!5H", 0x8180, 1, int(v6), 0, 0) + question + answer, self.client_address)
            return
        if not question.endswith(b"\x04test\0\0\x01\0\x01"):
            return
        self.server.counts[case] += 1
        if case == "slowonly":
            fault = "slow" if self.server.primary else "servfail"
        else:
            fault = case if self.server.primary or case == "bothfail" else "ok"
        if fault == "drop":
            return
        time.sleep(0.4 if fault == "slow" else 0.015)
        rcode = {"nxdomain": 3, "servfail": 2, "bothfail": 2}.get(fault, 0)
        valid = rcode == 0 and fault != "empty" and case != "onlyv6"
        header = packet[:2] + struct.pack("!5H", 0x8180 | rcode, 1, int(valid), 0, 0)
        answer = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 20, 4) + socket.inet_aton(HOST)
        sock.sendto(header + question + (answer if valid else b""), self.client_address)


class Target(socketserver.BaseRequestHandler):
    """Respond directly, or simulate an HTTP proxy tunnel without forwarding."""

    @staticmethod
    def read_headers(stream):
        with stream.makefile("rb") as reader:
            first = reader.readline(1024).split()
            while reader.readline(4096).strip():
                pass
            return first

    def handle(self):
        self.request.settimeout(7)
        if self.request.recv(1, socket.MSG_PEEK) == b"C":
            command = self.read_headers(self.request)
            if command[:1] != [b"CONNECT"]:
                return
            self.request.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        with self.server.tls.wrap_socket(self.request, server_side=True) as stream:
            request = self.read_headers(stream)
            if len(request) != 3:
                return
            method, path, _ = request
            code, wait = path.decode().split("/")[-2:]
            if int(code) not in CODES or int(wait) not in (*DELAYS, 15):
                return
            self.server.methods.append((method.decode(), int(code)))
            time.sleep(int(wait) / 1000)
            with contextlib.suppress(OSError):
                stream.sendall(f"HTTP/1.1 {int(code)} Lab\r\nContent-Length: 0\r\n\r\n".encode())


class TargetServer(socketserver.ThreadingTCPServer):
    request_queue_size = 64  # URLTest starts all groups concurrently.


class TargetServer6(TargetServer):
    address_family = socket.AF_INET6


def configure_tls(target, folder):
    # 仅临时 URLTest 实例信任本次实验的证书，不改动系统信任库。
    openssl = shutil.which("openssl")
    if not openssl and os.name == "nt":
        openssl = Path(os.environ["ProgramFiles"]) / "Git/usr/bin/openssl.exe"
    if not openssl:
        raise RuntimeError("OpenSSL CLI is required")
    cert, key = Path(folder) / "lab.pem", Path(folder) / "lab.key"
    subprocess.run([openssl, "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:" + HOST,
                    "-days", "1", "-keyout", key, "-out", cert], check=True,
                   capture_output=True, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    target.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    target.tls.load_cert_chain(cert, key)
    return cert


def serve(stack, protocol, handler, addr=(HOST, 0)):
    server = stack.enter_context(protocol(addr, handler))
    server.daemon_threads = True
    server.counts = collections.Counter()
    server.methods = []
    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    stack.callback(server.shutdown)
    return server


def free_port(kind):
    with socket.socket(socket.AF_INET, kind) as sock:
        sock.bind((HOST, 0))
        return sock.getsockname()[1]


def dns_rules(mode):
    # 对应 push_node_domain_hedge_rules 的精确域名分支。
    # local 也使用模拟服务，竞速模式显式拒绝空应答。
    match = {"domain": NAMES}
    if mode == "bounded":
        return [
            dict(match, action="evaluate", server="bootstrap", tag="main", timeout="200ms",
                 disable_cache=True),
            dict(match_response="main", response_rcode="NOERROR", ip_accept_any=True,
                 action="respond"),
            dict(match, action="route", server="bootstrap-backup", timeout="2s",
                 disable_cache=True),
        ]
    if mode == "race":
        rules = []
        for tag in ("bootstrap", "bootstrap-backup"):
            rules += [
                dict(match, action="evaluate", server=tag, tag=tag, timeout="2s",
                     speculative=bool(rules), disable_cache=True),
                dict(match_response=tag, response_rcode="NOERROR", ip_accept_any=True,
                     action="respond", race=True),
            ]
        return rules + [dict(match, action="predefined", rcode="SERVFAIL")]
    rules = [dict(match, action="evaluate", server="bootstrap", disable_cache=True)]
    for action, server in (("evaluate", "bootstrap-backup"), ("route", "local")):
        for code in ("NXDOMAIN", "SERVFAIL"):
            rules.append(dict(match, match_response=True, response_rcode=code,
                              action=action, server=server, disable_cache=True))
    return rules + [dict(match, match_response=True, action="respond"),
                    dict(match, action="route", server="bootstrap", disable_cache=True)]


def config(mode, api_port, secret, target_port, upstreams):
    servers = [dict(type="udp", tag=tag, server=HOST, server_port=s.server_address[1])
               for tag, s in upstreams.items()]
    resolver = dict(server="bootstrap", rewrite_ttl=20, disable_optimistic_cache=True,
                    timeout="3s")
    inbounds, routes = [], []
    if mode != "explicit":
        port = free_port(socket.SOCK_DGRAM)
        servers.append(dict(type="udp", tag="lab-dns", server=HOST, server_port=port))
        resolver["server"] = "lab-dns"
        inbounds.append(dict(type="direct", tag="lab-in", network="udp", listen=HOST,
                             listen_port=port, override_address=HOST, override_port=53))
        routes.append(dict(inbound=["lab-in"], action="hijack-dns"))
    outbounds = [dict(type="direct", tag="plain", domain_resolver="local")]

    def probe(tag, code, wait):
        url = f"https://{HOST}:{target_port}/{code}/{wait}"
        outbounds.append(dict(type="urltest", tag="check-" + tag, outbounds=[tag], url=url))

    for case in CASES:
        outbounds.append(dict(type="http", tag=case, server=case + ".test",
                              server_port=target_port, domain_resolver=resolver,
                              connect_timeout="4s"))
        probe(case, 204, 15)
    if mode == "explicit":
        for code in CODES:
            tag = f"status-{code}"
            outbounds.append(dict(type="direct", tag=tag, domain_resolver="local"))
            probe(tag, code, 15)
        for ms in DELAYS:
            tag = f"wait-{ms}"
            outbounds.append(dict(type="direct", tag=tag, domain_resolver="local"))
            probe(tag, 204, ms)
    return dict(
        log=dict(level="debug", output="lab.log", disabled=False), inbounds=inbounds, outbounds=outbounds,
        route=dict(rules=routes, final="plain"),
        dns=dict(servers=servers, rules=dns_rules(mode), strategy="ipv4_only",
                 final="local", timeout="3s"),
        experimental=dict(clash_api=dict(external_controller=f"{HOST}:{api_port}",
                                         secret=secret)),
    )


@contextlib.contextmanager
def instance(binary, mode, target_port, upstreams, cert):
    api_port = free_port(socket.SOCK_STREAM)
    secret = secrets.token_hex(16)

    def api(path):
        conn = http.client.HTTPConnection(HOST, api_port, timeout=7)
        try:
            conn.request("GET", path, headers={"Authorization": "Bearer " + secret})
            response = conn.getresponse()
            return response.status, json.loads(response.read())
        finally:
            conn.close()

    with tempfile.TemporaryDirectory(prefix="auroweave-lab-") as folder:
        fixture = config(mode, api_port, secret, target_port, upstreams)
        if GENERATED:
            fixture["inbounds"] = GENERATED["inbounds"]
            fixture["route"]["rules"] = GENERATED["route"]["rules"]
            fixture["dns"]["servers"] = fixture["dns"]["servers"][:3] + GENERATED["dns"]["servers"]
            fixture["dns"]["strategy"] = GENERATED["dns"]["strategy"]
            fixture["dns"]["rules"] = GENERATED["dns"]["rules"]
            for src in GENERATED["outbounds"]:
                next(o for o in fixture["outbounds"] if o["tag"] == src["tag"]).update(src)
        fixture["certificate"] = dict(store="none", certificate_path=str(cert))
        (Path(folder) / "lab.json").write_text(json.dumps(fixture), encoding="utf-8")
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        with subprocess.Popen([binary, "run", "-c", "lab.json"], cwd=folder,
                              creationflags=flags, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as process:
            try:
                for _ in range(100):
                    if process.poll() is not None:
                        raise RuntimeError(process.stdout.read().decode(errors="replace"))
                    with contextlib.suppress(ConnectionRefusedError, ConnectionResetError):
                        if api("/version")[0] == 200:
                            break
                    time.sleep(0.05)
                else:
                    raise TimeoutError("Lab API did not start")

                yield api, Path(folder) / "lab.log"
            finally:
                if process.poll() is None:
                    process.terminate()
                process.communicate(timeout=5)


def run(binary, samples, modes):
    with contextlib.ExitStack() as stack:
        folder = stack.enter_context(tempfile.TemporaryDirectory(prefix="auroweave-cert-"))
        target = serve(stack, TargetServer, Target)
        cert = configure_tls(target, folder)
        if GENERATED:
            target6 = serve(stack, TargetServer6, Target, ("::1", target.server_address[1]))
            target6.tls = target.tls
        upstreams = {}
        for tag in ("bootstrap", "bootstrap-backup", "local"):
            server = serve(stack, socketserver.ThreadingUDPServer, FakeDNS)
            server.primary = tag == "bootstrap"
            upstreams[tag] = server
        for mode in modes:
            for server in upstreams.values():
                server.counts.clear()
            target.methods.clear()
            with instance(binary, mode, target.server_address[1], upstreams, cert) as (api, log):
                # PostStart 自动为每个模拟组测试一个 URL。
                # 各组的叶节点独立，避免跨组复用历史记录。
                time.sleep(4.4)
                status, result = api("/proxies")
                if status != 200:
                    raise RuntimeError("Cannot read URLTest history")

                def measured(tag):
                    history = result["proxies"][tag]["history"]
                    return history[-1]["delay"] if history else None

                if mode == "explicit":
                    for code in CODES:
                        print("HTTPS HEAD", code, "observed", ("HEAD", code) in target.methods,
                              "delay_ms", measured(f"status-{code}"))
                        if ("HEAD", code) not in target.methods:
                            raise RuntimeError(f"Missing request for status {code}")
                        samples["status", code].append(measured(f"status-{code}"))
                    print("injected_ms", DELAYS, "observed_ms", [measured(f"wait-{ms}") for ms in DELAYS])
                    if any(measured(f"wait-{ms}") is None for ms in DELAYS):
                        raise RuntimeError("Missing timing result")
                    for ms in DELAYS:
                        samples["wait", ms].append(measured(f"wait-{ms}"))
                print(mode, "delay_ms primary backup local")
                for case in CASES:
                    counts = [s.counts[case] for s in upstreams.values()]
                    print(case, measured(case), *counts, flush=True)
                    samples[mode, case].append(measured(case))
                    if counts[0] == 0:
                        raise RuntimeError(f"Missing primary query for {case}")
                    if mode == "race" and case != "bothfail" and measured(case) is None:
                        for line in log.read_text(encoding="utf-8", errors="replace").splitlines():
                            if case + ".test" in line or f"check-{case}]" in line:
                                print("trace", line)
                    if GENERATED and case in ("onlyv6", "dual"):
                        print("AAAA", case, *[s.counts[case + "-v6"] for s in upstreams.values()])
                        if not upstreams["bootstrap"].counts[case + "-v6"]:
                            raise RuntimeError("No AAAA request for dual-stack node")
                    if GENERATED and (not counts[1] or counts[2] or (case != "bothfail" and not measured(case))):
                        raise RuntimeError(f"Generated rules failed for {case}")
                if not measured("ok") or measured("bothfail") is not None:
                    raise RuntimeError("Invalid positive or negative control")


if __name__ == "__main__":
    default = Path(__file__).resolve().parents[2] / "src-tauri/sidecar-bin/windows-x64/sing-box.exe"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--mode", choices=MODES, help="Run one variant only")
    parser.add_argument("--generated", action="store_true", help="Use Rust-generated resolver config supplied on stdin")
    args = parser.parse_args()
    if args.generated:
        if args.mode != "race":
            parser.error("generated config requires race mode")
        CASES += ("onlyv6", "dual")
        GENERATED = json.load(sys.stdin)
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    executable = args.binary.resolve(strict=True)
    print(subprocess.check_output([executable, "version"], text=True).splitlines()[0])
    samples = collections.defaultdict(list)
    for index in range(args.rounds):
        print("round", index + 1)
        run(executable, samples, [args.mode] if args.mode else MODES)
    print("mode case recorded total median_ms")
    for (mode, case), values in samples.items():
        valid = [value for value in values if value is not None]
        print(mode, case, len(valid), len(values), statistics.median(valid) if valid else "-")
