#!/usr/bin/env python3
"""Regenerate the notices for the release binaries from local build inputs."""

import argparse
import html
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "tools" / "licenses"
MUSL_TARGET = "x86_64-unknown-linux-musl"
TARGETS = (
    "aarch64-apple-darwin", MUSL_TARGET, "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu", "x86_64-pc-windows-gnu",
)
LICENSE_NAME = re.compile(r"^(COPYING|COPYRIGHT|LICEN[CS]E|NOTICE|UNLICENSE)([._-]|$)", re.I)
# Versions absent from archive paths, from rust-lang/rust's library/Cargo.lock and
# library/compiler-builtins/{compiler-builtins,libm}/Cargo.toml in the release tag.
RUST_SUPPLEMENTS = {"1.97.1": {"adler2": "2.0.1", "libm": "0.2.16", "compiler_builtins": "0.1.160"}}


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


class Notices:
    def __init__(self):
        self.entries = [
            "Flatcode third-party notices",
            "Release targets: " + ", ".join(TARGETS),
            "The Cargo inventory includes normal and build dependencies for these targets.\n"
            "Each numbered reference points to a full notice in the final section.",
        ]
        self.texts = {}

    def add(self, heading, sources):
        refs = []
        for filename, content in sources:
            # Keep line breaks and attribution, and share identical texts between packages.
            content = "\n".join(line.rstrip() for line in content.strip("\n").splitlines())
            if not content.strip():
                raise ValueError(f"empty notice: {heading} / {filename}")
            number = self.texts.setdefault(content, len(self.texts) + 1)
            refs.append(f"  [{number}] {filename}")
        if not refs:
            raise ValueError(f"no license texts: {heading}")
        self.entries.append("\n".join([heading, *refs]))

    def render(self):
        blocks = [*self.entries, "Full license texts and copyright notices"]
        blocks.extend(f"[{number}]\n{text}" for text, number in self.texts.items())
        return "\n\n".join(blocks) + "\n"


def source_headers(directory):
    headers = {}
    for path in sorted((directory / "src").rglob("*.rs")):
        with path.open(encoding="utf-8") as source:
            prefix = source.read(4096)
        for block in re.findall(r"(?m)(?:^//(?:[ \t].*|)\n)+", prefix):
            if re.search(r"^//\s*Copyright\s+(?:\d|\(c\)|©)", block, re.M | re.I) and "W3C" not in block:
                text = "\n".join(line[2:].removeprefix(" ") for line in block.splitlines())
                headers.setdefault(text, []).append(str(path.relative_to(directory)))
    return [(", ".join(paths), text) for text, paths in headers.items()]


def cargo_packages(notices):
    packages = {}
    for target in TARGETS:
        metadata = json.loads(output("cargo", "metadata", "--locked", "--offline",
                                     "--filter-platform", target, "--format-version", "1"))
        manifests = {(p["name"], "v" + p["version"]): p for p in metadata["packages"]}
        tree = output("cargo", "tree", "--locked", "--offline", "--target", target,
                      "--edges", "normal,build", "--prefix", "none", "--format", "{p}")
        for row in tree.splitlines():
            key = tuple(row.split()[:2])
            p = manifests[key]
            if Path(p["manifest_path"]) != ROOT / "Cargo.toml":
                packages[key] = p

    notices.entries.append("Cargo packages")
    for _, p in sorted(packages.items()):
        directory = Path(p["manifest_path"]).parent
        if p["source"] is None:
            # ProperTee publishes its license at its Cargo workspace root.
            workspace = json.loads(output("cargo", "metadata", "--offline", "--no-deps",
                                          "--format-version", "1", "--manifest-path", p["manifest_path"]))
            base = Path(workspace["workspace_root"])
            files = list(path for path in base.iterdir() if LICENSE_NAME.match(path.name))
            url = p["repository"]
        else:
            base = directory
            files = [path for path in base.rglob("*") if LICENSE_NAME.match(path.name)]
            url = f"https://crates.io/crates/{p['name']}/{p['version']}"
        if p["license_file"]:
            files.append(directory / p["license_file"])
        if p["name"] == "winapi-x86_64-pc-windows-gnu":
            # The import-library crate omits the shared winapi-rs license files.
            owner = packages[("winapi", "v0.3.9")]
            assert owner["repository"] == p["repository"]
            base = Path(owner["manifest_path"]).parent
            files.extend([base / "LICENSE-MIT", base / "LICENSE-APACHE"])
        sources = [(str(path.relative_to(base)), path.read_text(encoding="utf-8"))
                   for path in sorted(set(files)) if path.is_file()]
        if not sources:
            raise ValueError(f"no license file for {p['name']} {p['version']}")
        sources.extend(source_headers(directory))
        if p["name"] == "cursor-icon":
            source = (directory / "src/lib.rs").read_text(encoding="utf-8")
            start = source.index("// This file contains a portion")
            end = source.index("\n", source.index("END OF W3C SHORT NOTICE", start))
            notice = "\n".join(line.removeprefix("//").removeprefix(" ") for line in source[start:end].splitlines())
            sources.append(("src/lib.rs (W3C license and short notice)", notice))
        if p["name"] == "x11rb-protocol":
            # The generated bindings come from these xcb-proto definitions.
            # The published crate points to the versioned directory in its upstream checkout.
            readme = (directory / "README.md").read_text(encoding="utf-8")
            version = re.search(r"xcb-proto-([\d.]+)/COPYING", readme)[1]
            fname = f"xcb-proto-{version}.txt"
            sources.append((fname, (SOURCES / fname).read_text(encoding="utf-8")))
        license_id = p["license"] or p["license_file"]
        notices.add(f"{p['name']} {p['version']} | {license_id}\n  {url}", sources)


def plain(fragment):
    return " ".join(html.unescape(re.sub("<[^>]+>", " ", fragment)).split())


def musl_version(path):
    # Darwin ar cannot extract the GNU-format member from rustup's libc.a.
    data = path.read_bytes()
    if not data.startswith(b"!<arch>\n"):
        raise ValueError(f"invalid ar archive: {path}")
    pos = 8
    while pos < len(data):
        header = data[pos:pos + 60]
        size = int(header[48:58])
        pos += 60
        if header[:16].rstrip().rstrip(b"/") in (b"version.lo", b"version.o"):
            member = data[pos:pos + size]
            if b"__libc_version" in member:
                return re.search(rb"\x00(\d+\.\d+\.\d+)\x00", member)[1].decode()
        pos += size + size % 2
    raise ValueError(f"missing musl version in {path}")


def rust_toolchain(notices):
    version = output("rustc", "--version").split()[1]
    if version not in RUST_SUPPLEMENTS:
        raise ValueError(f"verify the library and compiler-builtins versions for Rust {version} in RUST_SUPPLEMENTS")
    pinned = RUST_SUPPLEMENTS[version]
    sysroot = Path(output("rustc", "--print", "sysroot"))
    docs = sysroot / "share/doc/rust"
    licenses = docs / "licenses"
    library = (docs / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    full = (docs / "COPYRIGHT.html").read_text(encoding="utf-8")
    in_tree = library.split('<h2 id="in-tree-files">', 1)[1].split('<h2 id="out-of-tree-dependencies">', 1)[0]
    statements = [plain(p) for p in re.findall(r"<p>(.*?)</p>", in_tree, re.S)]
    ids = set()
    for line in statements:
        if line.startswith("License:"):
            ids.update(re.findall(r"[\w.+-]+", line[len("License:"):]))
    texts = [(name, (licenses / (name + ".txt")).read_text(encoding="utf-8"))
             for name in sorted(ids - {"AND", "OR", "WITH"})]
    notices.add(f"Rust standard library {version}\n  https://github.com/rust-lang/rust/tree/{version}/library",
                [("COPYRIGHT-library.html (in-tree files)", "\n".join(statements)), *texts])

    # Some dependencies of libstd have their notices in the whole-toolchain report.
    # Match rlib source paths to that report. A few archives omit their versions.
    reports = {}
    for report in (full, library):
        sections = re.split(r"<h3>📦 ([^<]+)</h3>", report)
        for title, section in zip(sections[1::2], sections[2::2]):
            name, pkg_version = re.fullmatch(r"(.+?)-(\d+\.\d+\.\d+.*)", html.unescape(title)).groups()
            reports.setdefault(name.replace("-", "_"), {})[pkg_version] = (title, section)
    selected = {}
    for target in TARGETS:
        files = Path(output("rustc", "--print", "target-libdir", "--target", target))
        if not list(files.glob("libstd-*.rlib")):
            raise ValueError(f"install the Rust target {target} before generating notices")
        for archive in files.glob("lib*-*.rlib"):
            name = archive.name[3:].split("-", 1)[0]
            # Rust's library/windows_link is an in-tree shim, distinct from
            # the windows-link Cargo dependency listed above.
            if name == "windows_link" and b"library\\windows_link\\src" in archive.with_suffix(".rmeta").read_bytes():
                continue
            if name not in reports and name != "compiler_builtins":
                continue
            data = archive.read_bytes()
            if "windows" in target:
                data = data.replace(b"\\", b"/")
            if name == "compiler_builtins":
                if b"/libm/" not in data:
                    continue
                name = "libm"
            candidates = reports[name]
            exact = [v for v, (title, _) in candidates.items() if f"/rust/deps/{title}/".encode() in data]
            if not exact and name not in pinned:
                raise ValueError(f"look up the version of {name} in the Rust {version} sources")
            for v in exact or [pinned[name]]:
                title, section = candidates[v]
                selected[title] = section
    for title, section in sorted(selected.items()):
        license_id = plain(section.split("<b>License:</b>", 1)[1].split("</p>", 1)[0])
        files = re.findall(r"<summary><code>(.*?)</code></summary>\s*<pre>(.*?)</pre>", section, re.S)
        notices.add(f"{title} | {license_id} | Rust toolchain",
                    [(html.unescape(f), html.unescape(t)) for f, t in files])
    notices.add(f"compiler_builtins {pinned['compiler_builtins']} | MIT AND Apache-2.0 WITH LLVM-exception "
                "AND (MIT OR Apache-2.0)\n"
                f"  https://github.com/rust-lang/rust/blob/{version}/library/compiler-builtins/LICENSE.txt\n"
                "  Includes LLVM compiler-rt and the libm math routines listed above.\n"
                "  Copyright (c) 2009-2016 by the contributors listed in CREDITS.TXT\n"
                "  https://github.com/llvm/llvm-project/blob/main/compiler-rt/CREDITS.TXT",
                [(name, (licenses / (name + ".txt")).read_text(encoding="utf-8"))
                 for name in ("MIT", "Apache-2.0", "LLVM-exception")])

    linux_runtime(notices, version, licenses)


def linux_runtime(notices, version, licenses):
    native = Path(output("rustc", "--print", "target-libdir", "--target", MUSL_TARGET)) / "self-contained"
    musl = musl_version(native / "libc.a")
    notices.add(f"musl libc {musl} | Linux static executable\n  https://musl.libc.org/releases/musl-{musl}.tar.gz",
                [("COPYRIGHT", (SOURCES / f"musl-{musl}-COPYRIGHT").read_text(encoding="utf-8"))])
    if not (native / "libunwind.a").is_file():
        raise ValueError("expected the Rust musl target to contain LLVM libunwind")
    notices.add(f"LLVM libunwind | Linux static executable, Rust {version}\n"
                "  https://github.com/llvm/llvm-project/blob/llvmorg-22.1.6/libunwind/LICENSE.TXT",
                [("libunwind/LICENSE.TXT", (SOURCES / "libunwind-LICENSE.txt").read_text(encoding="utf-8"))])
    gcc = re.search(rb"GCC: \(GNU\) ([\d.]+)", (native / "crtbeginS.o").read_bytes())[1].decode()
    notices.add(f"GCC {gcc} startup objects (crtbeginS.o, crtendS.o) | Linux static executable\n"
                "  Copyright (C) 1991-2019 Free Software Foundation, Inc.\n"
                f"  https://gcc.gnu.org/git/?p=gcc.git;a=blob;f=libgcc/crtstuff.c;hb=releases/gcc-{gcc}",
                [(name, (licenses / (name + ".txt")).read_text(encoding="utf-8"))
                 for name in ("GPL-3.0-or-later", "GCC-exception-3.1")])
    notices.add("Zig 0.17.0 compiler runtime and LLVM libunwind | GNU/Linux x86-64 and AArch64, Windows x86-64\n"
                "  https://ziglang.org/",
                [(name, (SOURCES / name).read_text(encoding="utf-8"))
                 for name in ("zig-LICENSE.txt", "libunwind-LICENSE.txt")])
    notices.add("MinGW-w64 runtime | Windows x86-64 | Zig 0.17.0, lib/libc/mingw\n"
                "  https://www.mingw-w64.org/",
                [("COPYING", (SOURCES / "mingw-w64-COPYING").read_text(encoding="utf-8"))])
    notices.add("GNU C Library startup and support objects | GNU/Linux x86-64 and AArch64 | LGPL-2.1-or-later\n"
                "  Copyright (C) 1995-2026 Free Software Foundation, Inc.\n"
                "  Sources: Zig 0.17.0, lib/libc/glibc. Shared libraries are supplied by the host.\n"
                "  https://www.gnu.org/software/libc/",
                [("LGPL-2.1", (SOURCES / "LGPL-2.1.txt").read_text(encoding="utf-8"))])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="report stale distribution notices without writing")
    args = parser.parse_args()
    notices = Notices()
    cargo_packages(notices)
    rust_toolchain(notices)
    outputs = {"THIRD-PARTY-NOTICES": notices.render().encode(), "LICENSE": (ROOT / "LICENSE").read_bytes()}
    for name, content in outputs.items():
        path = ROOT / "dist" / name
        if path.is_file() and path.read_bytes() == content:
            continue
        if args.check:
            raise SystemExit(f"dist/{name} is out of date; run python3 tools/third_party_notices.py")
        path.write_bytes(content)


if __name__ == "__main__":
    main()
