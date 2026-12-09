#!/usr/bin/env python3
"""为 OpenWrt 打 svcd 包：opkg 出 .ipk，apk 出 .apk。

本工具把同一个 musl `svcd` 二进制包成目标版本线实际使用的包格式，并生成
procd 启动脚本、持久目录配置与安装脚本。目标版本线来自仓库根的
`targets.toml`（`--openwrt <版本线>`），架构来自 `--target`。

用法：
    python3 tools/openwrt_package.py --binary target/.../svcd \\
        --target x86_64 --openwrt 25.12 --version 0.1.92 --outdir dist
    python3 tools/openwrt_package.py --check dist/svcd_0.1.92-r1_x86_64.ipk
    python3 tools/openwrt_package.py --check-targets [--targets-file targets.toml]
    python3 tools/openwrt_package.py --matrix
    python3 tools/openwrt_package.py --selftest

产物是确定性的：固定 mtime/uid/gid、tar 按名字排序、gzip 头不写时间戳；
同一输入两次构建的字节相同。

退出码：0 = 通过，1 = 包或目标清单不符合约束，2 = 参数或 I/O 错误。
"""
import argparse
import contextlib
import gzip
import hashlib
import io
import json
import os
import re
import sys
import tarfile
import tempfile

ARCHES = ("x86_64", "aarch64", "armv7")
# 仓库统一的三架构标签 -> rust target（与 .github/workflows/build.yml 一致）。
RUST_TARGETS = {
    "x86_64": "x86_64-unknown-linux-musl",
    "aarch64": "aarch64-unknown-linux-musl",
    "armv7": "armv7-unknown-linux-musleabihf",
}
PACKAGE_MANAGERS = ("opkg", "apk")
EPOCH = 315532800  # 1980-01-01T00:00:00Z；tar/gzip 都用它，保证字节稳定。
MIN_FREE_KB = 8 * 1024  # 安装后至少留给插件/日志/配置的空间（spec §9）。
VERSION_LINE_RE = re.compile(r"^[0-9]{2}\.[0-9]{2}$")
VERSION_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9.+~_-]*$")
KERNEL_RE = re.compile(r"^>=([0-9]+)\.([0-9]+)$")

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
DEFAULT_TARGETS = os.path.join(REPO, "targets.toml")
LICENSE_PATH = os.path.join(REPO, "LICENSE")
CONF_EXAMPLE_PATH = os.path.join(REPO, "svcd.conf.example")

# 包内入口别名：svcd 是 multicall 二进制，按 argv[0] 分派。
LINKS = {
    "usr/bin/svc": "/usr/sbin/svcd",
    "usr/bin/plugin": "/usr/sbin/svcd",
    "usr/bin/mcp": "/usr/sbin/svcd",
}
SVCD_PATH = "/usr/sbin/svcd"
INIT_PATH = "/etc/init.d/svcd"
CONF_PATH = "/etc/svcd/svcd.conf"


class ConfigError(Exception):
    """targets.toml 或输入路径不合法；对应退出码 2。"""


# --------------------------------------------------------------------------
# targets.toml：只支持本文件用到的 TOML 子集（表头、字符串、布尔、字符串数组）。
# Python 3.10 没有标准库 tomllib，CI/本机也都不额外装依赖，所以这里自己解析。
# --------------------------------------------------------------------------


def _strip_comment(line):
    kept = []
    quoted = False
    for char in line:
        if char == '"':
            quoted = not quoted
        if char == "#" and not quoted:
            break
        kept.append(char)
    return "".join(kept)


def _split_table_path(header, lineno):
    parts = []
    current = []
    quoted = False
    for char in header:
        if char == '"':
            quoted = not quoted
            continue
        if char == "." and not quoted:
            parts.append("".join(current).strip())
            current = []
        else:
            current.append(char)
    parts.append("".join(current).strip())
    if any(not part for part in parts):
        raise ConfigError("第 {} 行：表头有空路径段".format(lineno))
    return parts


def _parse_value(raw, lineno):
    text = raw.strip()
    if text == "true":
        return True
    if text == "false":
        return False
    if len(text) >= 2 and text.startswith('"') and text.endswith('"'):
        body = text[1:-1]
        if '"' in body:
            raise ConfigError("第 {} 行：字符串里不允许再出现双引号".format(lineno))
        return body
    if text.startswith("[") and text.endswith("]"):
        body = text[1:-1].strip()
        if not body:
            return []
        items = []
        current = []
        quoted = False
        for char in body:
            if char == '"':
                quoted = not quoted
                current.append(char)
            elif char == "," and not quoted:
                items.append("".join(current).strip())
                current = []
            else:
                current.append(char)
        items.append("".join(current).strip())
        values = []
        for item in items:
            if not (len(item) >= 2 and item.startswith('"') and item.endswith('"')):
                raise ConfigError("第 {} 行：数组元素必须是字符串".format(lineno))
            values.append(item[1:-1])
        return values
    raise ConfigError("第 {} 行：不支持的值 {!r}".format(lineno, text))


def parse_toml(text):
    """把 targets.toml 解析成 dict；只支持本文件用到的子集。"""
    root = {}
    table = root
    for lineno, rawline in enumerate(text.splitlines(), 1):
        line = _strip_comment(rawline).strip()
        if not line:
            continue
        if line.startswith("[") and line.endswith("]"):
            table = root
            for part in _split_table_path(line[1:-1], lineno):
                node = table.get(part)
                if node is None:
                    node = {}
                    table[part] = node
                elif not isinstance(node, dict):
                    raise ConfigError("第 {} 行：{} 已经是值，不能再当表".format(lineno, part))
                table = node
            continue
        if "=" not in line:
            raise ConfigError("第 {} 行：不是 key = value".format(lineno))
        key, _, value = line.partition("=")
        key = key.strip()
        if key.startswith('"') and key.endswith('"'):
            key = key[1:-1]
        if not key:
            raise ConfigError("第 {} 行：空 key".format(lineno))
        if key in table:
            raise ConfigError("第 {} 行：重复的 key {}".format(lineno, key))
        table[key] = _parse_value(value, lineno)
    return root


def load_targets(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            text = handle.read()
    except OSError as error:
        raise ConfigError("读不了 targets 文件 {}：{}".format(path, error))
    return parse_toml(text)


def release_list(doc):
    """按版本从新到旧返回 [{'line': '25.12', ...}]。"""
    table = doc.get("openwrt")
    if not isinstance(table, dict) or not table:
        raise ConfigError("targets.toml 缺少非空的 [openwrt] 表")
    releases = []
    for line, item in table.items():
        if not VERSION_LINE_RE.match(line):
            raise ConfigError("openwrt.{}：版本线必须是 YY.MM".format(line))
        if not isinstance(item, dict):
            raise ConfigError("openwrt.{}：必须是表".format(line))
        releases.append(dict(item, line=line))
    releases.sort(key=lambda item: tuple(int(part) for part in item["line"].split(".")), reverse=True)
    return releases


def target_problems(doc):
    """targets.toml 违反约束的地方；空列表 = 可用。"""
    try:
        releases = release_list(doc)
    except ConfigError as error:
        return [str(error)]
    problems = []
    active = 0
    for release in releases:
        prefix = "openwrt.{}".format(release["line"])
        arch = release.get("arch")
        if not isinstance(arch, list) or not arch:
            problems.append(prefix + ".arch 必须是非空数组")
        else:
            unknown = [item for item in arch if item not in ARCHES]
            if unknown:
                problems.append(prefix + ".arch 含未知架构: " + ", ".join(unknown))
            if len(set(arch)) != len(arch):
                problems.append(prefix + ".arch 有重复项")
        kernel = release.get("kernel")
        match = KERNEL_RE.match(kernel) if isinstance(kernel, str) else None
        if match is None:
            problems.append(prefix + ".kernel 必须形如 >=5.15")
        elif (int(match.group(1)), int(match.group(2))) < (5, 15):
            problems.append(prefix + ".kernel 低于 5.15: " + kernel)
        if release.get("package_manager") not in PACKAGE_MANAGERS:
            problems.append(prefix + ".package_manager 必须是 opkg 或 apk")
        if not isinstance(release.get("eol"), bool):
            problems.append(prefix + ".eol 必须是 true/false")
        elif release.get("eol") is False:
            active += 1
    if active == 0:
        problems.append("至少要有一条未 EOL 的版本线")
    return problems


def check_targets(path):
    try:
        doc = load_targets(path)
    except ConfigError as error:
        print("error: " + str(error), file=sys.stderr)
        return 2
    problems = target_problems(doc)
    if problems:
        for problem in problems:
            print("error: " + problem, file=sys.stderr)
        print("targets: 不符合约束: " + path)
        return 1
    releases = release_list(doc)
    active = [item for item in releases if item.get("eol") is False]
    print("targets: " + os.path.abspath(path))
    for release in releases:
        state = "eol" if release.get("eol") else "active"
        print(
            "  {:<6} {:<7} arch={} kernel {}".format(
                release["line"],
                state,
                ",".join(release["arch"]),
                release["kernel"],
            )
        )
    print(
        "targets: ok ({} line(s): {} active, {} eol)".format(
            len(releases), len(active), len(releases) - len(active)
        )
    )
    return 0


def build_matrix(doc):
    """给 CI 的 matrix.include：未 EOL 线 × 该线的架构。"""
    jobs = []
    for release in release_list(doc):
        if release.get("eol") is True:
            continue
        for arch in release.get("arch", []):
            jobs.append(
                {
                    "line": release["line"],
                    "arch": arch,
                    "package_manager": release["package_manager"],
                    "rust_target": RUST_TARGETS[arch],
                    "artifact": "svcd-" + RUST_TARGETS[arch],
                }
            )
    return {"include": jobs}


# --------------------------------------------------------------------------
# 包内容：procd 脚本、配置、安装脚本。
# --------------------------------------------------------------------------


def procd_script():
    """procd 入口；启动前选持久目录，并通过环境变量覆盖 data/logs。"""
    return """#!/bin/sh /etc/rc.common
# /etc/init.d/svcd — OpenWrt procd 服务入口（由 tools/openwrt_package.py 生成）。
# 手工修改会在下一次打包时被覆盖；要改行为请改打包脚本。
USE_PROCD=1
START=90
STOP=10

SVCD_BIN=/usr/sbin/svcd
SVCD_CONF=/etc/svcd/svcd.conf
SVCD_OVERLAY_ROOT=/overlay/svcd
SVCD_VAR_ROOT=/var/lib/svcd

# OpenWrt 默认把 /var 指到 /tmp（tmpfs）：日志与配置在重启后会丢。
# 判据两条，任一成立就按易失处理：/var 是 /tmp 的符号链接，或 df -T 报 tmpfs。
svcd_var_is_volatile() {
    if [ -L /var ] && [ "$(readlink -f /var)" = "/tmp" ]; then
        return 0
    fi
    df -T /var 2>/dev/null | awk 'NR == 2 { print $2 }' | grep -qx tmpfs
}

# 持久数据根：/var 可写且持久时用 /var，否则用 overlayfs 的 /overlay。
svcd_persistent_root() {
    if svcd_var_is_volatile; then
        [ -d /overlay ] || return 1
        echo "$SVCD_OVERLAY_ROOT"
    else
        echo "$SVCD_VAR_ROOT"
    fi
}

start_service() {
    local root
    if ! root="$(svcd_persistent_root)"; then
        echo "svcd: /var 是易失文件系统且 /overlay 不存在，找不到持久数据目录" >&2
        return 1
    fi
    mkdir -p "$root/data" "$root/logs" || return 1

    procd_open_instance
    procd_set_param command "$SVCD_BIN" run --foreground --conf "$SVCD_CONF"
    # 环境变量优先于 /etc/svcd/svcd.conf；两份路径保持一致。
    procd_set_param env SVCD_DATA_DIR="$root/data" SVCD_LOGS_DIR="$root/logs"
    procd_set_param respawn 3600 5 5
    procd_set_param stdout 1
    procd_set_param stderr 1
    procd_close_instance
}
"""


def config_file():
    return """# svcd — OpenWrt 嵌入式运行配置（由 tools/openwrt_package.py 生成）。
#
# 路径默认落在 /overlay/svcd：OpenWrt 的 /var 通常是 tmpfs，写进去重启就丢。
# /etc/init.d/svcd 启动前会再判断一次 /var 是否持久，并用环境变量
# SVCD_DATA_DIR / SVCD_LOGS_DIR 覆盖这里的 data_dir / logs_dir。
# 环境变量优先于本文件；手工改路径时两处要一起改。
#
# 服务只监听 loopback；需要 LAN 访问时先 `svc lan passwd`，再把 bind 改成
# 0.0.0.0:8787 并确保网络可信（核心不提供 TLS）。
config_dir = /etc/svcd
data_dir = /overlay/svcd/data
logs_dir = /overlay/svcd/logs
bind = 127.0.0.1:8787
"""


def preinst_script(payload_kb):
    """安装前检查持久文件系统的剩余空间。

    门槛是「装完后仍留 8 MiB」：本次要写入 payload_kb KiB，所以安装前要求
    free >= MIN_FREE_KB + PAYLOAD_KB。IPKG_INSTROOT 非空表示离线 rootfs
    （镜像构建），没有运行时文件系统可查，直接跳过。
    """
    return """#!/bin/sh
# svcd 安装前检查（由 tools/openwrt_package.py 生成）。
# 门槛：装完后持久文件系统至少还要有 8 MiB 可用；本次写入 PAYLOAD_KB KiB，
# 因此安装前要求 free >= MIN_FREE_KB + PAYLOAD_KB。
[ -n "${{IPKG_INSTROOT:-}}" ] && exit 0

MIN_FREE_KB=8192
PAYLOAD_KB={payload}

svcd_var_is_volatile() {{
    if [ -L /var ] && [ "$(readlink -f /var)" = "/tmp" ]; then
        return 0
    fi
    df -T /var 2>/dev/null | awk 'NR == 2 {{ print $2 }}' | grep -qx tmpfs
}}

if [ -d /overlay ]; then
    root=/overlay
elif ! svcd_var_is_volatile; then
    root=/var
else
    echo "svcd: /var 是易失文件系统且 /overlay 不存在，无法确认持久空间" >&2
    exit 1
fi

free_kb="$(df -Pk "$root" 2>/dev/null | awk 'NR == 2 {{ print $4 }}')"
if [ -z "$free_kb" ]; then
    echo "svcd: 量不到 $root 的剩余空间" >&2
    exit 1
fi

need_kb=$((MIN_FREE_KB + PAYLOAD_KB))
if [ "$free_kb" -lt "$need_kb" ]; then
    echo "svcd: $root 只剩 ${{free_kb}} KiB，需要 ${{need_kb}} KiB" \\
        "（${{PAYLOAD_KB}} KiB 载荷 + 8 MiB 余量）" >&2
    exit 1
fi
exit 0
""".format(payload=payload_kb)


def postinst_script():
    return """#!/bin/sh
# svcd 安装后：注册开机自启并交给 procd 拉起（由 tools/openwrt_package.py 生成）。
[ -n "${IPKG_INSTROOT:-}" ] && exit 0
/etc/init.d/svcd enable || exit 1
/etc/init.d/svcd start || /etc/init.d/svcd restart || exit 1
exit 0
"""


def prerm_script():
    return """#!/bin/sh
# svcd 卸载/升级前：先停服务并取消开机自启（由 tools/openwrt_package.py 生成）。
[ -n "${IPKG_INSTROOT:-}" ] && exit 0
[ -x /etc/init.d/svcd ] || exit 0
/etc/init.d/svcd stop || true
/etc/init.d/svcd disable || true
exit 0
"""


def read_file(path, what):
    try:
        with open(path, "rb") as handle:
            return handle.read()
    except OSError as error:
        raise ConfigError("读不了{} {}：{}".format(what, path, error))


def payload_files(binary, conf_example=CONF_EXAMPLE_PATH, license_path=LICENSE_PATH):
    """包内常规文件：路径（无前导 /）-> (mode, bytes)。"""
    return {
        "usr/sbin/svcd": (0o755, read_file(binary, "二进制")),
        "etc/init.d/svcd": (0o755, procd_script().encode("utf-8")),
        "etc/svcd/svcd.conf": (0o644, config_file().encode("utf-8")),
        "etc/svcd/svcd.conf.example": (0o644, read_file(conf_example, "配置示例")),
        "usr/share/doc/svcd/LICENSE": (0o644, read_file(license_path, "LICENSE")),
    }


def payload_kb(files):
    total = sum(len(data) for _, data in files.values())
    return max(1, (total + 1023) // 1024)


def directory_entries(paths):
    dirs = set()
    for path in paths:
        parts = path.split("/")
        for index in range(1, len(parts)):
            dirs.add("/".join(parts[:index]))
    return sorted(dirs)


def tar_entries(files, links):
    """把文件/符号链接展开成含父目录的有序 tar 条目。"""
    entries = [(name, "dir", 0o755, b"") for name in directory_entries(list(files) + list(links))]
    entries += [(name, "file", mode, data) for name, (mode, data) in sorted(files.items())]
    entries += [(name, "link", 0o777, target) for name, target in sorted(links.items())]
    # 目录名补斜杠再排序，保证父目录总在子项前面。
    entries.sort(key=lambda entry: entry[0] + ("/" if entry[1] == "dir" else ""))
    return entries


def tgz_bytes(entries, prefix=""):
    raw = io.BytesIO()
    with gzip.GzipFile(fileobj=raw, mode="wb", compresslevel=9, mtime=0, filename="") as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for name, kind, mode, payload in entries:
                info = tarfile.TarInfo(prefix + name + ("/" if kind == "dir" else ""))
                info.mode = mode
                info.mtime = EPOCH
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                if kind == "dir":
                    info.type = tarfile.DIRTYPE
                    tar.addfile(info)
                elif kind == "link":
                    info.type = tarfile.SYMTYPE
                    info.linkname = payload
                    tar.addfile(info)
                else:
                    info.size = len(payload)
                    tar.addfile(info, io.BytesIO(payload))
    return raw.getvalue()


def control_entries(manager, payload_kb_value):
    """ipk 的 control.tar 成员或 apk 的安装脚本（名字沿用各自格式）。"""
    if manager == "opkg":
        control = (
            "Package: svcd\n"
            "Version: {version}-r1\n"
            "Architecture: {arch}\n"
            "Maintainer: svcd authors\n"
            "Section: utils\n"
            "Priority: optional\n"
            "Installed-Size: {size}\n"
            "License: MIT\n"
            "Description: svcd service supervisor and plugin host (embedded)\n"
            " svcd supervises services and plugins; this package is the OpenWrt\n"
            " embedded build (HTTP console and MCP kept, no TLS, no WebView).\n"
        )
        return {
            "control": (0o644, control.encode("utf-8")),
            "preinst": (0o755, preinst_script(payload_kb_value).encode("utf-8")),
            "postinst": (0o755, postinst_script().encode("utf-8")),
            "prerm": (0o755, prerm_script().encode("utf-8")),
            "conffiles": (0o644, (CONF_PATH + "\n").encode("utf-8")),
        }
    # apk（apk-tools 2 的 tar.gz 布局）用点前缀脚本名。
    return {
        ".pre-install": (0o755, preinst_script(payload_kb_value).encode("utf-8")),
        ".post-install": (0o755, postinst_script().encode("utf-8")),
        ".pre-deinstall": (0o755, prerm_script().encode("utf-8")),
    }


def fill_control(control, version, arch, size_kb):
    """control 文本里的版本、架构与安装大小占位符在构建时填。"""
    filled = {}
    for name, (mode, data) in control.items():
        if name == "control":
            text = data.decode("utf-8").format(version=version, arch=arch, size=size_kb)
            data = text.encode("utf-8")
        filled[name] = (mode, data)
    return filled


def pkginfo_text(version, arch, payload_bytes):
    return """# Generated by tools/openwrt_package.py — do not edit.
pkgname = svcd
pkgver = {version}-r1
pkgdesc = svcd service supervisor and plugin host (embedded)
url = https://github.com/webxxxxx/plugin-manager
builddate = {epoch}
packager = svcd authors
size = {size}
arch = {arch}
license = MIT
origin = svcd
maintainer = svcd authors
""".format(
        version=version, arch=arch, size=payload_bytes, epoch=EPOCH
    )


def ar_bytes(members):
    """最小 ar 写入器（.ipk 用）：固定元数据，成员顺序即参数顺序。"""
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        header = "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n".format(
            name, "0", "0", "0", "100644", str(len(data))
        )
        out += header.encode("ascii")
        out += data
        if len(data) % 2:
            out += b"\n"
    return bytes(out)


def write_ipk(files, links, control, out):
    data = tgz_bytes(tar_entries(files, links), prefix="./")
    control_tar = tgz_bytes(
        [(name, "file", mode, data) for name, (mode, data) in sorted(control.items())],
        prefix="./",
    )
    blob = ar_bytes(
        [
            ("debian-binary", b"2.0\n"),
            ("control.tar.gz", control_tar),
            ("data.tar.gz", data),
        ]
    )
    with open(out, "wb") as handle:
        handle.write(blob)
    return out


def write_apk(files, links, scripts, pkginfo, out):
    entries = [(".PKGINFO", "file", 0o644, pkginfo.encode("utf-8"))]
    entries += [(name, "file", mode, data) for name, (mode, data) in sorted(scripts.items())]
    entries += tar_entries(files, links)
    entries.sort(key=lambda entry: entry[0] + ("/" if entry[1] == "dir" else ""))
    blob = tgz_bytes(entries)
    with open(out, "wb") as handle:
        handle.write(blob)
    return out


def build(binary, arch, manager, version, outdir, conf_example=CONF_EXAMPLE_PATH, license_path=LICENSE_PATH):
    """按目标版本线的包管理器构建一个包，返回路径。"""
    if arch not in ARCHES:
        raise ConfigError("未知架构 " + arch)
    if manager not in PACKAGE_MANAGERS:
        raise ConfigError("未知包管理器 " + manager)
    if not VERSION_RE.match(version):
        raise ConfigError("非法 --version: " + version)
    files = payload_files(binary, conf_example, license_path)
    size_kb = payload_kb(files)
    os.makedirs(outdir, exist_ok=True)
    if manager == "opkg":
        control = fill_control(control_entries("opkg", size_kb), version, arch, size_kb)
        out = os.path.join(outdir, "svcd_{}-r1_{}.ipk".format(version, arch))
        return write_ipk(files, LINKS, control, out)
    scripts = control_entries("apk", size_kb)
    payload_bytes = sum(len(data) for _, data in files.values())
    out = os.path.join(outdir, "svcd-{}-r1.{}.apk".format(version, arch))
    return write_apk(files, LINKS, scripts, pkginfo_text(version, arch, payload_bytes), out)


# --------------------------------------------------------------------------
# 校验：解包一个包并断言布局与脚本约束。
# --------------------------------------------------------------------------


def read_tar_members(blob):
    members = []
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as tar:
        for member in tar.getmembers():
            data = b""
            if member.isfile():
                extracted = tar.extractfile(member)
                if extracted is not None:
                    data = extracted.read()
            members.append((member, data))
    return members


def read_ar(blob):
    if not blob.startswith(b"!<arch>\n"):
        raise ValueError("不是 ar 归档")
    members = {}
    offset = 8
    while offset < len(blob):
        header = blob[offset : offset + 60]
        if len(header) < 60 or header[58:60] != b"`\n":
            raise ValueError("ar 头不完整")
        name = header[0:16].decode("utf-8").strip().rstrip("/")
        size_text = header[48:58].decode("utf-8").strip()
        if not name or not size_text:
            raise ValueError("ar 头缺名字或大小")
        size = int(size_text)
        start = offset + 60
        members[name] = blob[start : start + size]
        offset = start + size + (size % 2)
    return members


def normalised(name):
    name = name.replace("\\", "/")
    while name.startswith("./"):
        name = name[2:]
    return name.rstrip("/")


def member_map(members):
    mapped = {}
    problems = []
    for member, data in members:
        name = normalised(member.name)
        if name in mapped:
            problems.append("重复条目 " + name)
        mapped[name] = (member, data)
    return mapped, problems


def metadata_problems(members, label):
    problems = []
    names = [member.name for member, _ in members]
    if names != sorted(names):
        problems.append(label + " 的 tar 条目没有按名字排序")
    for member, _ in members:
        if member.uid or member.gid:
            problems.append(label + " 的 {} uid/gid 不是 0".format(member.name))
        if member.mtime != EPOCH:
            problems.append(label + " 的 {} mtime 不是固定值".format(member.name))
    return problems


def script_problems(scripts, label):
    problems = []
    pre = scripts.get("preinst") or scripts.get(".pre-install")
    post = scripts.get("postinst") or scripts.get(".post-install")
    pre_remove = scripts.get("prerm") or scripts.get(".pre-deinstall")
    if pre is None:
        problems.append(label + " 缺安装前脚本（opkg: preinst / apk: .pre-install）")
    else:
        text = pre.decode("utf-8", "replace")
        for needle in ("MIN_FREE_KB=8192", "df -Pk", "/overlay", "exit 1"):
            if needle not in text:
                problems.append(label + " 的安装前脚本缺空间检查: " + needle)
    if post is None:
        problems.append(label + " 缺安装后脚本（opkg: postinst / apk: .post-install）")
    else:
        text = post.decode("utf-8", "replace")
        for needle in ("enable", "start"):
            if needle not in text:
                problems.append(label + " 的安装后脚本缺 " + needle)
    if pre_remove is None:
        problems.append(label + " 缺卸载前脚本（opkg: prerm / apk: .pre-deinstall）")
    else:
        text = pre_remove.decode("utf-8", "replace")
        for needle in ("stop", "disable"):
            if needle not in text:
                problems.append(label + " 的卸载前脚本缺 " + needle)
    return problems


def data_layout_problems(files, label):
    problems = []
    for required in (
        "usr/sbin/svcd",
        "etc/init.d/svcd",
        "etc/svcd/svcd.conf",
        "etc/svcd/svcd.conf.example",
        "usr/share/doc/svcd/LICENSE",
    ):
        if required not in files:
            problems.append(label + " 缺文件 " + required)
    svcd = files.get("usr/sbin/svcd")
    if svcd is not None and (svcd[0].mode & 0o111) == 0:
        problems.append(label + " 的 usr/sbin/svcd 不可执行")
    init = files.get("etc/init.d/svcd")
    if init is not None:
        text = init[1].decode("utf-8", "replace")
        for needle in ("USE_PROCD=1", "procd_open_instance", "SVCD_DATA_DIR", "SVCD_LOGS_DIR", "/overlay/svcd", "readlink", "df -T"):
            if needle not in text:
                problems.append(label + " 的 procd 脚本缺 " + needle)
    conf = files.get("etc/svcd/svcd.conf")
    if conf is not None:
        text = conf[1].decode("utf-8", "replace")
        if "data_dir = /overlay/svcd/data" not in text:
            problems.append(label + " 的 svcd.conf 没有持久 data_dir")
        if "logs_dir = /overlay/svcd/logs" not in text:
            problems.append(label + " 的 svcd.conf 没有持久 logs_dir")
    return problems


def verify(path):
    """0 = 包符合布局与脚本约束，1 = 不符合，2 = 读不了或不是包。"""
    extension = os.path.splitext(path)[1].lower()
    if extension not in (".ipk", ".apk"):
        print("error: 只认 .ipk / .apk: " + path, file=sys.stderr)
        return 2
    try:
        with open(path, "rb") as handle:
            blob = handle.read()
        if extension == ".ipk":
            members = read_ar(blob)
            if members.get("debian-binary") != b"2.0\n":
                print("error: debian-binary 必须是 2.0\\n", file=sys.stderr)
                return 1
            control_members = read_tar_members(members["control.tar.gz"])
            data_members = read_tar_members(members["data.tar.gz"])
        else:
            data_members = read_tar_members(blob)
            control_members = []
    except (OSError, KeyError, ValueError, tarfile.TarError, EOFError) as error:
        print("error: 读不了包 {}：{}".format(path, error), file=sys.stderr)
        return 2

    data, problems = member_map(data_members)
    control, control_problems = member_map(control_members)
    problems += control_problems
    problems += metadata_problems(control_members, "control")
    problems += metadata_problems(data_members, "data")
    problems += data_layout_problems(data, "data")
    if extension == ".ipk":
        problems += script_problems({name: value[1] for name, value in control.items()}, "control")
        if control.get("conffiles") is None or CONF_PATH.encode() not in control["conffiles"][1]:
            problems.append("control 的 conffiles 没有登记 " + CONF_PATH)
    else:
        problems += script_problems({name: value[1] for name, value in data.items()}, "data")
        pkginfo = data.get(".PKGINFO")
        if pkginfo is None:
            problems.append("apk 缺 .PKGINFO")
        else:
            text = pkginfo[1].decode("utf-8", "replace")
            for needle in ("pkgname = svcd", "pkgver = ", "arch = ", "size = "):
                if needle not in text:
                    problems.append("PKGINFO 缺 " + needle)

    for problem in problems:
        print("error: " + problem, file=sys.stderr)
    print("package: " + path)
    print("format:  " + extension.lstrip("."))
    print("entries: " + ", ".join(sorted(data)))
    if problems:
        print("layout:  wrong")
        return 1
    print("layout:  ok")
    return 0


# --------------------------------------------------------------------------
# 自检：确定性、坏包拒绝、targets 规则（注入测试）。
# --------------------------------------------------------------------------


def selftest():
    failures = []
    cases = 0

    def expect(name, ok):
        nonlocal cases
        cases += 1
        print(("ok   " if ok else "FAIL ") + name)
        if not ok:
            failures.append(name)

    with tempfile.TemporaryDirectory(prefix="svcd-openwrt-selftest-") as temp:
        binary = os.path.join(temp, "svcd")

        def quiet_verify(path):
            # 负例的报错是预期输出；自检只报 pass/fail。
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                return verify(path)

        with open(binary, "wb") as handle:
            handle.write(b"\x7fELF\x02\x01\x01\x00svcd musl stub\x00" * 64)

        ipk = build(binary, "x86_64", "opkg", "0.0.0", os.path.join(temp, "ipk-a"))
        ipk_again = build(binary, "x86_64", "opkg", "0.0.0", os.path.join(temp, "ipk-b"))
        apk = build(binary, "aarch64", "apk", "0.0.0", os.path.join(temp, "apk-a"))
        apk_again = build(binary, "aarch64", "apk", "0.0.0", os.path.join(temp, "apk-b"))

        expect("ipk 布局通过", quiet_verify(ipk) == 0)
        expect("apk 布局通过", quiet_verify(apk) == 0)
        expect(
            "同一输入两次 ipk 字节相同",
            hashlib.sha256(open(ipk, "rb").read()).hexdigest()
            == hashlib.sha256(open(ipk_again, "rb").read()).hexdigest(),
        )
        expect(
            "同一输入两次 apk 字节相同",
            hashlib.sha256(open(apk, "rb").read()).hexdigest()
            == hashlib.sha256(open(apk_again, "rb").read()).hexdigest(),
        )

        files = payload_files(binary)
        size_kb = payload_kb(files)
        good_control = fill_control(control_entries("opkg", size_kb), "0.0.0", "x86_64", size_kb)

        broken_files = dict(files)
        del broken_files["etc/init.d/svcd"]
        broken = os.path.join(temp, "missing-procd.ipk")
        write_ipk(broken_files, LINKS, good_control, broken)
        expect("缺 procd 脚本的 ipk 被拒", quiet_verify(broken) == 1)

        no_space = dict(good_control)
        no_space["preinst"] = (
            0o755,
            no_space["preinst"][1].replace(b"MIN_FREE_KB=8192", b"MIN_FREE_KB=0"),
        )
        broken = os.path.join(temp, "no-space-check.ipk")
        write_ipk(files, LINKS, no_space, broken)
        expect("缺空间检查的 ipk 被拒", quiet_verify(broken) == 1)

        broken = os.path.join(temp, "no-pkginfo.apk")
        write_apk(files, LINKS, control_entries("apk", size_kb), "pkgname = svcd\n", broken)
        expect("缺 .PKGINFO 字段的 apk 被拒", quiet_verify(broken) == 1)

        garbage = os.path.join(temp, "garbage.ipk")
        with open(garbage, "wb") as handle:
            handle.write(b"not an ar archive")
        expect("不是包的 .ipk 是输入错误", quiet_verify(garbage) == 2)

        # targets.toml 规则：好输入通过，坏输入各自红。
        good = (
            '[openwrt]\n'
            '[openwrt."25.12"]\n'
            'arch = ["x86_64", "aarch64", "armv7"]\n'
            'kernel = ">=5.15"\n'
            'package_manager = "apk"\n'
            "eol = false\n"
        )
        expect("合法的 targets 通过", target_problems(parse_toml(good)) == [])
        expect(
            "缺 arch 的 targets 被拒",
            any("arch" in problem for problem in target_problems(parse_toml(good.replace('arch = ["x86_64", "aarch64", "armv7"]', "arch = []")))),
        )
        expect(
            "坏包管理器的 targets 被拒",
            any("package_manager" in problem for problem in target_problems(parse_toml(good.replace('"apk"', '"rpm"')))),
        )
        expect(
            "全 EOL 的 targets 被拒",
            any("未 EOL" in problem for problem in target_problems(parse_toml(good.replace("eol = false", "eol = true")))),
        )
        expect(
            "kernel 低于 5.15 的 targets 被拒",
            any("5.15" in problem for problem in target_problems(parse_toml(good.replace('">=5.15"', '">=5.10"')))),
        )
        try:
            parse_toml("[openwrt\n")
        except ConfigError:
            expect("坏 TOML 被拒", True)
        else:
            expect("坏 TOML 被拒", False)

    if failures:
        print("self-test FAILED: {} case(s)".format(len(failures)))
        return 1
    print("self-test: ok ({} cases)".format(cases))
    return 0


# --------------------------------------------------------------------------
# 入口。
# --------------------------------------------------------------------------


def fail(message):
    print("error: " + message, file=sys.stderr)
    return 2


def main(argv=None):
    parser = argparse.ArgumentParser(description="Package svcd for OpenWrt (ipk/apk).")
    parser.add_argument("--binary", help="musl svcd 二进制")
    parser.add_argument("--target", help="架构：" + "|".join(ARCHES))
    parser.add_argument("--openwrt", help="targets.toml 里的版本线，例如 25.12")
    parser.add_argument("--version", help="包版本，不含 v 前缀，例如 0.1.92")
    parser.add_argument("--outdir", default="dist", help="产物目录（默认 dist）")
    parser.add_argument("--check", metavar="PACKAGE", help="校验一个 .ipk/.apk")
    parser.add_argument("--check-targets", action="store_true", help="校验 targets.toml")
    parser.add_argument("--matrix", action="store_true", help="输出 CI matrix JSON")
    parser.add_argument("--targets-file", default=DEFAULT_TARGETS, help="targets.toml 路径")
    parser.add_argument("--selftest", action="store_true", help="运行注入测试并退出")
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()
    if args.check:
        return verify(args.check)
    if args.check_targets:
        return check_targets(args.targets_file)
    if args.matrix:
        try:
            doc = load_targets(args.targets_file)
        except ConfigError as error:
            return fail(str(error))
        problems = target_problems(doc)
        if problems:
            for problem in problems:
                print("error: " + problem, file=sys.stderr)
            return 1
        print(json.dumps(build_matrix(doc), ensure_ascii=False, separators=(",", ":")))
        return 0

    for name in ("binary", "target", "openwrt", "version"):
        if not getattr(args, name):
            return fail("--{} is required".format(name))
    if args.target not in ARCHES:
        return fail("--target 必须是 " + "|".join(ARCHES) + "，收到 " + args.target)
    if not os.path.isfile(args.binary):
        return fail("二进制不存在: " + args.binary)
    try:
        doc = load_targets(args.targets_file)
        problems = target_problems(doc)
        if problems:
            for problem in problems:
                print("error: " + problem, file=sys.stderr)
            return 1
        releases = {release["line"]: release for release in release_list(doc)}
        release = releases.get(args.openwrt)
        if release is None:
            return fail("targets.toml 没有版本线 " + args.openwrt)
        if release.get("eol") is not False:
            return fail("版本线 {} 已 EOL，打包跳过".format(args.openwrt))
        if args.target not in release["arch"]:
            return fail("版本线 {} 不覆盖架构 {}".format(args.openwrt, args.target))
        package = build(
            args.binary,
            args.target,
            release["package_manager"],
            args.version,
            args.outdir,
        )
    except ConfigError as error:
        return fail(str(error))
    except OSError as error:
        return fail("写包失败: " + str(error))

    print("package: " + package)
    print("format:  " + os.path.splitext(package)[1].lstrip("."))
    print("size:    {:,} B".format(os.path.getsize(package)))
    digest = hashlib.sha256()
    with open(package, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    print("sha256:  " + digest.hexdigest())
    return verify(package)


if __name__ == "__main__":
    with contextlib.suppress(BrokenPipeError):
        sys.exit(main())
