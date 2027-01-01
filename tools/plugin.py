"""DeskGlaze plugin toolkit. Python 3.10+, no runtime dependencies."""
import argparse
import json
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SDK = (ROOT / "sdk/deskglaze.d.ts").read_text(encoding="utf-8")
API = int(re.search(r"DeskGlaze API (\d+)", SDK)[1])
PERMS = set(re.findall(r"'(\w+)'", re.search(r"type DGPermission = (.*?);", SDK)[1]))
KEY = re.compile(r"[a-zA-Z0-9._-]{1,48}")
NEW = {"contribute", "provides", "command", "isolate", "instance", "background"}
LEGACY_PERMS = {"net", "run", "window", "media", "layer", "layout", "ipc"}
SINGLE = {"js", "api", "run", "permissions", "provides", "place", "version", "panel", "isolate", "background"}

def check(root):
    data = {}
    unique = set()
    errors = []
    path = root / "plugin.ini"
    for line, raw in enumerate(path.read_text(encoding="utf-8-sig").splitlines(), 1):
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        k, sep, v = raw.partition("=")
        k, v = k.strip(), v.strip()
        base = k.split(".")[0]
        if not sep or not k or (k in data and base in SINGLE):
            errors.append(f"{line}: malformed or duplicate {k}")
        data[k] = v
        if base == "permissions":
            for p in v.split(","):
                if p.strip() and p.strip() not in PERMS:
                    errors.append(f"{line}: unknown permission {p}")
        if base == "command":
            name, _, title = v.partition("|")
            marker = (k,name.strip())
            if not KEY.fullmatch(name.strip()) or not title.strip() or marker in unique:
                errors.append(f"{line}: invalid or duplicate command")
            unique.add(marker)
        if base == "contribute":
            place, _, name = v.partition(":")
            if place not in {"bar","dock","control","island","layer"} or not KEY.fullmatch(name) or (k,place) in unique:
                errors.append(f"{line}: invalid or duplicate contribution")
            unique.add((k,place))
        if base == "instance":
            if not KEY.fullmatch(v) or (k,v) in unique:
                errors.append(f"{line}: invalid or duplicate instance")
            unique.add((k,v))
        if base == "js":
            if not re.fullmatch(r"[^./\\:][^/\\:]*\.js",v) or not (root / v).is_file():
                errors.append(f"{line}: invalid or missing JS entry")
            elif shutil.which("node"):
                result = subprocess.run(["node","--input-type=module","--check"],input=(root/v).read_bytes())
                if result.returncode:
                    errors.append(f"{line}: invalid JavaScript")
    version = int(data.get("api",0))
    permissions = set(map(str.strip, data.get("permissions","").split(","))) - {""}
    uses_api10 = NEW.intersection(k.split(".")[0] for k in data) or permissions - LEGACY_PERMS
    if permissions.intersection({"calendar","sound","spectrum"}) and version < 11:
        errors.append("sound, calendar and spectrum require api=11")
    if "waveform" in permissions and (version < 12 or "spectrum" not in permissions):
        errors.append("waveform requires api=12 and spectrum")
    if not 0 <= version <= API or (uses_api10 and version < 10):
        errors.append(f"expected a compatible api (host {API}, new extensions require 10)")
    if "provides" in data and data["provides"]!="island-host":
        errors.append("unknown provider")
    if data.get("provides") and data.get("js") and "island" not in permissions:
        errors.append("JS provider must request island")
    if data.get("slot") and data.get("provides"):
        errors.append("tray slots cannot be island providers")
    if any(k.startswith(("opt_", "flash_")) for k in data) and root.name != "island" and not data.get("provides"):
        errors.append("island options require provides=island-host")
    if sum(k[0]=="instance" for k in unique) > 16:
        errors.append("too many instances")
    if not data.get("name"):
        errors.append("name is required")
    if errors:
        raise ValueError("\n".join(errors))
    print(f"{root.name}: OK (API {version})",flush=True)
    return data

def create(root):
    if not re.fullmatch("[a-z0-9][a-z0-9-]{1,31}",root.name):
        raise ValueError("use a lowercase plugin id")
    root.mkdir(parents=True)
    (root/"plugin.ini").write_text(f"name={root.name}\nversion=1.0.0\napi={API}\nauthor=sample-author\ndesc=Hello DeskGlaze\njs=main.js\npanel=custom\ncommand=hello | Hello\n",encoding="utf-8")
    shutil.copyfile(ROOT/"sdk/deskglaze.d.ts",root/"deskglaze.d.ts")
    (root/"main.js").write_text('/// <reference path="./deskglaze.d.ts" />\ndesk.bar({text:"Hello"});\ndesk.commands.register("hello",{title:"Hello"},()=>desk.notify("Hello"));\ndesk.panel([{tag:"button",text:"Hello",act:"hello"}]);\n',encoding="utf-8")

def pack(root,output):
    files = sorted(f for f in root.iterdir() if not f.name.startswith(".") and not f.name.endswith((".d.ts",".dg.zip")))
    if len(files)>20 or sum(f.stat().st_size for f in files)>20*1024**2:
        raise ValueError("package exceeds file count or size limit")
    for f in files:
        if not re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9._-]{0,63}",f.name) or f.name.endswith(".") or not f.is_file() or f.is_symlink() or f.resolve().parent!=root or f==output:
            raise ValueError(f"expected a regular file: {f}")
    with zipfile.ZipFile(output,"x",zipfile.ZIP_DEFLATED) as z:
        for f in files:
            # Stable packages across machines and edits that only change timestamps.
            z.writestr(zipfile.ZipInfo(f.name), f.read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
    print(output)

def dev(root,exe,once):
    # Use a temporary data folder. Never overwrite an installed plugin or its settings.
    with tempfile.TemporaryDirectory(prefix="deskglaze-dev-") as tmp:
        last = None
        with subprocess.Popen([str(exe),"--plugin-host"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,encoding="utf-8") as proc:
            lock = threading.Lock()
            errors = []
            rev = 0

            def send(**kw):
                with lock:
                    if not proc.stdin.closed:
                        print(json.dumps(dict(id=root.name,**kw),ensure_ascii=False),file=proc.stdin,flush=True)

            def preview():
                for line in proc.stdout:
                    print(line,end="",flush=True)
                    msg=json.loads(line)
                    if msg["t"]=="error" and once:
                        errors.append(msg["text"])
                    if msg["t"]!="rpc" or msg.get("rev")!=rev:
                        continue
                    req=json.loads(msg["body"])
                    reply={"seq":req["seq"]}
                    if req["method"]=="stats":
                        reply["value"]=dict(cpu=13,mem=42,mem_total=16,mem_used=6.72,disk_free=100,battery=85)
                    elif req["method"]=="bus":
                        reply["value"]=0
                    else:
                        reply["error"]="unavailable in preview"
                    send(t="event",name="response",data=reply)

            print("Preview: simulated stats, no bus peers, no shell actions.",file=sys.stderr)
            reader=threading.Thread(target=preview,daemon=True)
            reader.start()
            try:
                while proc.poll() is None:
                    stamp = sorted((f.name,f.stat().st_mtime_ns) for f in root.iterdir())
                    if stamp!=last:
                        last=stamp
                        m=check(root)
                        if not m.get("js"):
                            raise ValueError("dev needs a JS entry. Preview declarative plugins in DeskGlaze.")
                        settings={}
                        for l in (root/"plugin.ini").read_text(encoding="utf-8-sig").splitlines():
                            if l.startswith("set="):
                                k,_,control=l[4:].split("|",2)
                                parts=control.strip().split()
                                settings[k.strip()]=(" ".join(parts[1:]).split(";")[0].partition(":")[2] if parts[0]=="choice" else parts[4] if parts[0]=="slider" else " ".join(parts[1:]))
                        rev+=1
                        send(t="load",dir=str(root),file=m["js"],sets=settings,data=tmp,perms=[s.strip() for s in m.get("permissions","").split(",") if s.strip()],lang="zh",level=int(m.get("api",0)),api=API,rev=rev)
                        if m.get("provides")=="island-host":
                            send(t="event",name="islandState",data=dict(version=1,rev=1,width=190,height=32,expanded=False,focus="demo",activities=[dict(id="demo",level="active",text="Preview",value=70)]))
                    time.sleep(0.5)
                    if once:
                        break
            finally:
                with lock:
                    proc.stdin.close()
                try:
                    proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
                reader.join()
            if errors:
                raise ValueError("\n".join(errors))
            if proc.returncode:
                raise ValueError(f"plugin host exited {proc.returncode}")

def check_version(root):
    raw=(root/"plugin.ini").read_text(encoding="utf-8-sig")
    match=re.search(r"^version\s*=\s*(\d+\.\d+\.\d+)\s*$",raw,re.M)
    if not match:
        raise ValueError("pack requires version=x.y.z")
    return match[1]

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action",choices=["create","check","pack","dev"])
    parser.add_argument("folder",type=Path)
    parser.add_argument("--output",type=Path)
    parser.add_argument("--exe",type=Path,default=ROOT/"target/debug/deskglaze.exe")
    parser.add_argument("--once",action="store_true")
    args=parser.parse_args()
    root=args.folder.resolve()
    if args.action=="create":
        create(root)
    if args.action=="dev":
        dev(root,args.exe.resolve(),args.once)
    else:
        check(root)
    if args.action=="pack":
        version=check_version(root)
        pack(root,args.output or root.with_name(root.name+"-"+version+".zip"))

if __name__=="__main__":
    try:
        main()
    except (OSError,KeyError,ValueError,IndexError) as exc:
        sys.exit(str(exc))
    except KeyboardInterrupt:
        pass
