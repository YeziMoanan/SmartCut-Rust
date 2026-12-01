"""Assemble an auditable Windows preview from explicit release inputs (Python 3.11+)."""
import argparse
import hashlib
import json
import re
import subprocess
import zipfile
from pathlib import Path

PE_NAMES = {"smartcut-cli.exe", "smartcut-premiere.exe", "SmartCut.Desktop.exe", "SmartCut.Desktop.dll"}
MEDIA_LIB = re.compile(r"(ffmpeg|ffprobe|(?:lib)?av(?:codec|format|filter|util|device)|(?:lib)?sw(?:scale|resample)|postproc|opencv|ffmpeg[-_]sys)", re.I)
ARCHIVE_HEADERS = (b"PK\x03\x04", b"7z\xbc\xaf\x27\x1c", b"\x1f\x8b", b"Rar!\x1a", b"MSCF", b"\xfd7zXZ")

def json_bytes(obj):
    return (json.dumps(obj, indent=2, ensure_ascii=False, sort_keys=True) + "\n").encode()

def digest(data):
    return hashlib.sha256(data).hexdigest()

def capture(*args):
    return subprocess.check_output(args, text=True, errors="replace", stdin=subprocess.DEVNULL)

def audit_binary(path, dumpbin, private_roots):
    data = path.read_bytes()
    if not data.startswith(b"MZ"):
        raise ValueError(f"Expected a PE file: {path.name}")
    for root in private_roots:
        for root_text in (str(root), str(root).replace("\\", "/")):
            for codec in ("utf-8", "utf-16-le"):
                if root_text.encode(codec).lower() in data.lower():
                    raise ValueError(f"Build path embedded in {path.name}: {root_text}")
    output = capture(dumpbin, "/nologo", "/dependents", path)
    dlls = sorted(set(re.findall(r"^\s*([\w.-]+\.dll)\s*$", output, re.M | re.I)), key=str.lower)
    if any(MEDIA_LIB.search(dll) for dll in dlls):
        raise ValueError(f"Media library imported by {path.name}: {dlls}")
    if path.name.startswith("smartcut-") and any(re.match(r"(vcruntime|msvcp|vcomp)\d", dll, re.I) for dll in dlls):
        raise ValueError(f"The bootstrap CLI needs a system Visual C++ Redistributable: {path.name}")
    if not dlls and path.name != "SmartCut.Desktop.dll":
        raise ValueError(f"No PE dependencies reported for {path.name}")
    return dlls

def build(args):
    source, publish, rust = args.source, args.publish, args.rust
    meta = json.loads(args.metadata.read_text("utf-8-sig"))
    version = next(p["version"] for p in meta["packages"] if p["name"] == "smartcut-cli")
    payload = {}
    imports = {}
    def add(name, path):
        if name in payload:
            raise ValueError(f"Duplicate package entry {name}")
        data = path.read_bytes()
        if data.startswith(ARCHIVE_HEADERS):
            raise ValueError(f"Unexpected nested archive {name}")
        if data.startswith(b"MZ"):
            if name not in PE_NAMES:
                raise ValueError(f"Unexpected executable {name}")
            imports[name] = audit_binary(path, args.dumpbin, args.private_root)
        payload[name] = data
    for name in sorted(PE_NAMES):
        add(name, (rust if name.startswith("smartcut-") else publish) / name)
    for name in ("SmartCut.Desktop.deps.json", "SmartCut.Desktop.runtimeconfig.json"):
        add(name, publish / name)
    for name in ("README.md", "LICENSE", "ai-worker/requirements.txt", "ai-worker/llm-requirements.txt"):
        add(name, source / name)
    for name in ("SmartCut.ps1", "Start-SmartCut.ps1", "一键补齐环境并启动.cmd",
                 "Setup-SmartCut.ps1", "environment-pins.json", "Setup-SmartCutAI.ps1",
                 "smartcut-asr-win-x64.json", "smartcut-rank-win-x64.json"):
        add(name, source / "installer" / name)
        if name.endswith(".cmd"):
            payload[name] = payload[name].replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")
    for name in ("manifest.json", "panel.js", "host.js", "index.html"):
        add("premiere/panel/" + name, source / "premiere" / "panel" / name)
    for path in sorted((source / "docs").glob("*.md")):
        add(path.relative_to(source).as_posix(), path)
    components, dependencies = [], []
    for package in sorted(meta["packages"], key=lambda p: p["id"]):
        name, v = package["name"], package["version"]
        if MEDIA_LIB.search(name):
            raise ValueError(f"Media crate linked into package: {name}")
        ref = f"pkg:cargo/{name}@{v}"
        component = {"type":"library", "name":name, "version":v, "bom-ref":ref, "purl":ref}
        if package["license"]:
            component["licenses"] = [{"expression":package["license"]}]
        components.append(component)
        if package["source"]:
            root = Path(package["manifest_path"]).parent
            for license_file in sorted(root.iterdir()):
                if license_file.is_file() and re.match(r"^(?:LICENSE|LICENCE|COPYING|NOTICE)(?:$|[.-])", license_file.name, re.I):
                    add(f"licenses/{name}-{v}/{license_file.name}", license_file)
            if name == "libsqlite3-sys":
                header = (root / "sqlite3" / "sqlite3.h").read_text("utf-8")
                native_version = re.search(r'(?m)^#define SQLITE_VERSION\s+"([^"]+)"', header).group(1)
                components.append({"type":"library","name":"SQLite","version":native_version,"bom-ref":"sqlite-amalgamation",
                                "description":"Amalgamation linked through bundled libsqlite3-sys; public domain."})
    refs = {p["id"]:f"pkg:cargo/{p['name']}@{p['version']}" for p in meta["packages"]}
    for node in meta["resolve"]["nodes"]:
        children = sorted({refs[d] for d in node["dependencies"] if d in refs})
        if refs[node["id"]].startswith("pkg:cargo/libsqlite3-sys@"):
            children.append("sqlite-amalgamation")
        dependencies.append({"ref":refs[node["id"]], "dependsOn":children})
    dependencies.sort(key=lambda row:row["ref"])
    components.sort(key=lambda row:row["bom-ref"])
    runtime = json.loads(payload["SmartCut.Desktop.runtimeconfig.json"])["runtimeOptions"]
    frameworks = runtime["frameworks"] if "frameworks" in runtime else [runtime["framework"]]
    for framework in frameworks:
        components.append({"type":"framework","name":framework["name"],"version":framework["version"],"scope":"excluded",
                           "description":"Shared framework supplied by the Windows Desktop Runtime."})
    project = {"type":"application","name":"SmartCut-Rust","version":version}
    payload["SBOM.cdx.json"] = json_bytes({"bomFormat":"CycloneDX","specVersion":"1.5","version":1,
        "metadata":{"component":project},"components":components, "dependencies":dependencies})
    sysroot = Path(capture("rustc","--print","sysroot").strip())
    add("licenses/rust/COPYRIGHT-library.html",sysroot / "share/doc/rust/COPYRIGHT-library.html")
    manifest = {"commit":args.commit,"version":version,"rustc":capture("rustc","--version").strip(),
                "dotnetSdk":capture("dotnet","--version").strip(),"sharedFrameworks":frameworks,"peImports":imports,
                "externallyInstalled":["FFmpeg","ffprobe","Python AI dependencies in ai-worker/*requirements.txt","model weights","Premiere Pro"],
                "files":{k:digest(v) for k,v in sorted(payload.items())}}
    payload["package-manifest.json"] = json_bytes(manifest)
    with zipfile.ZipFile(args.output,"x") as archive:
        for name,data in sorted(payload.items()):
            info = zipfile.ZipInfo(name,(2000,1,1,0,0,0))
            info.create_system = 0
            archive.writestr(info,data,compress_type=zipfile.ZIP_DEFLATED,compresslevel=9)
    with zipfile.ZipFile(args.output) as archive:
        if set(archive.namelist()) != set(payload) or archive.testzip():
            raise ValueError("Archive manifest mismatch")
        for name,expected in manifest["files"].items():
            if digest(archive.read(name)) != expected:
                raise ValueError(f"Archive checksum mismatch: {name}")
    print(f"Verified {len(payload)} ZIP members, {len(components)} SBOM components, {len(imports)} PE import tables.")

def compare(paths):
    def names(path):
        with zipfile.ZipFile(path) as archive:
            return {n:digest(archive.read(n)) for n in archive.namelist()}
    one,two=map(names,paths)
    for path in sorted(set(one) | set(two)):
        if one.get(path) != two.get(path):
            print("Different bytes:",path)

if __name__ == "__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compare",nargs=2,type=Path)
    for param in ("source","metadata","rust","publish","dumpbin","output"):
        parser.add_argument("--"+param,type=Path)
    parser.add_argument("--commit")
    parser.add_argument("--private-root",nargs="+",type=Path)
    options=parser.parse_args()
    if options.compare:
        compare(options.compare)
    else:
        build(options)
