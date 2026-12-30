"""Compare identical direct npm updates using a private, in-memory registry."""

import argparse
import json
import os
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PINS = Path(__file__).with_name("versions.env")
NAMES = [f"example-dependency-{i}" for i in range(1, 7)]
OLD, NEW = "1.0.0", "1.1.0"
MANIFEST, LOCK = Path("package.json"), Path("package-lock.json")
PREVIEW = [
    "upd --no-cache --output json package.json",
    "mise deps upgrade npm --bump --dry-run --json",
]
APPLY = ["upd --no-cache --apply --lock package.json", "mise deps upgrade npm --bump"]


class Registry(BaseHTTPRequestHandler):
    def do_GET(self):
        name = self.path.removeprefix("/")
        if name not in NAMES:
            self.send_error(404)
            return
        # A warm resolver can return the right answer without fetching it.
        (Path("home") / name).touch()
        versions = {}
        for version in (OLD, NEW):
            tarball = f"http://{self.headers['Host']}/{name}/-/{name}-{version}.tgz"
            versions[version] = {
                "name": name,
                "version": version,
                "dist": {"tarball": tarball, "shasum": version[2] * 40},
            }
        data = json.dumps(
            {"name": name, "versions": versions, "dist-tags": {"latest": NEW}}
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def verify(command, preview):
    result = subprocess.run(
        command.split(), check=False, capture_output=True, text=True, timeout=60
    )
    if result.returncode != int(preview and command.startswith("upd ")):
        raise RuntimeError(f"{command}: {result.stdout} {result.stderr}")
    expected = dict.fromkeys(NAMES, OLD if preview else NEW)
    if preview:
        report = json.loads(result.stdout)
        if command.startswith("upd "):
            if report["summary"]["errors"]:
                raise ValueError(report)
            changes = [
                (u["package"], u["current"], u["latest"])
                for f in report["files"]
                for u in f["updates"]
            ]
        else:
            changes = [(u["name"], u["from"], u["to"]) for u in report]
        if sorted(changes) != [(name, OLD, NEW) for name in NAMES]:
            raise ValueError(changes)
        for file in (MANIFEST, LOCK):
            if file.read_bytes() != (Path("original") / file).read_bytes():
                raise ValueError(f"{command} modified {file}")
    packages = json.loads(LOCK.read_text())["packages"]
    if (
        json.loads(MANIFEST.read_text())["dependencies"] != expected
        or packages[""]["dependencies"] != expected
        or {n: packages[f"node_modules/{n}"]["version"] for n in NAMES} != expected
        or Path("node_modules").exists()
    ):
        raise ValueError(f"{command} produced an unexpected dependency tree")


def benchmark(out, server):
    url = f"http://127.0.0.1:{server.server_port}"
    home = Path.cwd() / "home"
    home.mkdir()
    os.environ.update(
        HOME=str(home),
        XDG_CACHE_HOME=str(home / ".cache"),
        npm_config_cache=str(home / ".npm"),
        NPM_REGISTRY=url,
        npm_config_registry=url,
        NPM_CONFIG_REGISTRY=url,
        npm_config_audit="false",
        npm_config_update_notifier="false",
        MISE_EXPERIMENTAL="1",
        MISE_CACHE_DIR=str(home / "cache"),
    )
    Path(".npmrc").write_text(f"registry={url}/\n")
    MANIFEST.write_text(
        json.dumps(
            {
                "name": "example",
                "version": OLD,
                "dependencies": dict.fromkeys(NAMES, OLD),
            },
            indent=2,
        )
        + "\n"
    )
    subprocess.run(
        ["npm", "install", "--package-lock-only", "--ignore-scripts"],
        check=True,
        timeout=60,
    )
    Path("original").mkdir()
    for file in (MANIFEST, LOCK):
        (Path("original") / file).write_bytes(file.read_bytes())
    reset = 'mv home "$(mktemp -d ./run.XXXXXXXX)" && mkdir home && cp original/package*.json .'
    fetched = " && ".join(f"test -f home/{name}" for name in NAMES)
    for command in PREVIEW + APPLY:
        subprocess.run(reset, shell=True, check=True)
        verify(command, command in PREVIEW)
        if not all((home / name).exists() for name in NAMES):
            raise RuntimeError(f"{command} did not query all six packages")
        if command in APPLY:
            expected = Path(command.split()[0])
            expected.mkdir()
            for file in (MANIFEST, LOCK):
                (expected / file).write_bytes(file.read_bytes())
        print(f"Verified {len(NAMES)} changes for {command}", flush=True)

    # A successful upd preview with updates exits 1. Reject 0 and every error.
    for mode, commands in [
        (
            "preview",
            ["if " + PREVIEW[0] + "; then exit 1; else test $? = 1; fi", PREVIEW[1]],
        ),
        ("apply", APPLY),
    ]:
        checks = []
        for tool in ("upd", "mise"):
            expected = "original" if mode == "preview" else tool
            checks.extend(
                [
                    "--conclude",
                    fetched
                    + " && "
                    + " && ".join(
                        f"cmp {file} {expected}/{file}" for file in (MANIFEST, LOCK)
                    ),
                ]
            )
        subprocess.run(
            [
                "hyperfine",
                "--shell",
                "sh",
                "--runs",
                "10",
                "--warmup",
                "2",
                "--prepare",
                reset,
                *checks,
                "--export-json",
                str(out / f"{mode}.json"),
                *commands,
            ],
            check=True,
            timeout=300,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    out = parser.parse_args().output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    pins = dict(
        line.split("=", 1) for line in PINS.read_text().splitlines() if "=" in line
    )
    for tool, key in [
        ("upd", "NPM_UPD"),
        ("mise", "MISE"),
        ("npm", "NPM"),
        ("hyperfine", "HYPERFINE"),
    ]:
        version = subprocess.check_output(
            [tool, "--version"], text=True, timeout=15
        ).split()
        if pins[key + "_VERSION"] not in version:
            raise SystemExit(f"Wrong {tool} version: {version}")
    with tempfile.TemporaryDirectory() as work, ThreadingHTTPServer(
        ("127.0.0.1", 0), Registry
    ) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        os.chdir(work)
        try:
            benchmark(out, server)
        finally:
            server.shutdown()
