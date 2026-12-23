"""Build the downloadable local marketplace from its source (Python 3.8+)."""
import json
from pathlib import Path
from zipfile import ZIP_STORED, ZipFile, ZipInfo

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "architect-communication"
PLUGIN = Path("plugins/architect-communication")
FILES = [
    Path("README.md"),
    Path(".agents/plugins/marketplace.json"),
    *(PLUGIN / name for name in (
        "plugin.json", "mcp.json", ".mcp.json", ".codex-plugin/plugin.json",
        "bridge.py", "tools.json", "skills/architect-communication/SKILL.md",
    )),
]


def build():
    version = json.loads((SOURCE / PLUGIN / "plugin.json").read_text())["version"]
    output = HERE.parent / "static" / "downloads" / f"architect-communication-{version}.zip"
    output.parent.mkdir(parents=True, exist_ok=True)
    # Fixed entry order, timestamps, permissions and stored bytes make the ZIP
    # identical across hosts, including hosts with different zlib versions.
    with ZipFile(output, "w", compression=ZIP_STORED) as archive:
        for path in sorted(FILES):
            entry = ZipInfo("architect-communication-plugin/" + path.as_posix())
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, (SOURCE / path).read_bytes())
    return output


if __name__ == "__main__":
    print(build())
