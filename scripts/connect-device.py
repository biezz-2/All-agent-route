#!/usr/bin/env python3
"""CLI interaktif menyambungkan device ke OmniGate.

Menulis file konfigurasi client atau contoh upstream.
Tidak meminta token dan tidak menulis token.
"""
import argparse
import json
import pathlib
import sys

ENDPOINT = "https://aimcp.biezz.my.id/mcp"

CLIENTS = {
    "claude-code": ("generic-http-mcp.json", {"mcpServers": {"omnigate": {"type": "http", "url": ENDPOINT}}}),
    "vscode": ("vscode-mcp.json", {"servers": {"omnigate": {"type": "http", "url": ENDPOINT}}}),
    "android-studio": ("android-studio-mcp.json", {"mcpServers": {"omnigate": {"httpUrl": ENDPOINT}}}),
    "generic": ("generic-http-mcp.json", {"mcpServers": {"omnigate": {"type": "http", "url": ENDPOINT}}}),
}

UPSTREAM_YAML = """# Contoh entri upstream. Ganti placeholder. Jangan commit token asli.
- id: my-device-tools
  name: My Device Tools
  transport: streamable-http
  url: http://100.0.0.0:8765/mcp
  headers:
    Authorization: "Bearer ${MY_DEVICE_TOKEN}"
  default_tier: 0
  timeout_ms: 120000
"""


def ask(label, options):
    print(label)
    for i, option in enumerate(options, 1):
        print(f"  {i}. {option}")
    while True:
        raw = input("Pilih nomor: ").strip()
        if raw.isdigit() and 1 <= int(raw) <= len(options):
            return options[int(raw) - 1]
        print("Nomor tidak valid, coba lagi.")


def main():
    parser = argparse.ArgumentParser(description="Sambungkan device ke OmniGate")
    parser.add_argument("--role", choices=["client", "host"])
    parser.add_argument("--os", choices=["windows-pc", "windows-laptop", "linux-server"])
    parser.add_argument("--client", choices=sorted(CLIENTS))
    parser.add_argument("--out", default="omnigate-device")
    parser.add_argument("--yes", action="store_true", help="tanpa pertanyaan, pakai flag")
    args = parser.parse_args()

    role = args.role or ask("Peran device?", ["client", "host"])
    os_name = args.os or ask("Sistem operasi?", ["windows-pc", "windows-laptop", "linux-server"])
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    if role == "client":
        client = args.client or ask("Client MCP?", sorted(CLIENTS))
        filename, payload = CLIENTS[client]
        target = out / filename
        target.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"Konfigurasi ditulis: {target}")
        if client == "claude-code":
            print(f"Atau jalankan: claude mcp add --transport http omnigate {ENDPOINT}")
            print("Lalu buka Claude Code, ketik /mcp, pilih omnigate, login OAuth.")
        elif client == "vscode":
            print("Salin isi file ke konfigurasi MCP user VS Code, klik Start, login.")
        elif client == "android-studio":
            print("Settings, Tools, AI Assistant, Model Context Protocol, tambah server HTTP.")
        print("Verifikasi: daftar tool muncul dan satu tool baca berhasil dipanggil.")
    else:
        target = out / "upstream-server.yaml"
        target.write_text(UPSTREAM_YAML, encoding="utf-8")
        print(f"Contoh upstream ditulis: {target}")
        if os_name.startswith("windows"):
            print("Autostart: lihat templates/device/windows-scheduled-task.ps1")
            if os_name == "windows-laptop":
                print("Pastikan laptop tidak tidur dan Tailscale online.")
        else:
            print("Autostart: lihat templates/device/linux-systemd.service")
            print("File secret chmod 600 di luar repo.")
        print("Daftarkan di dashboard OmniGate, menu Upstream Servers, Add Server.")
        print("Sync sampai ACTIVE, lalu uji satu tool tier 0 end to end.")
    print("Token dibuat khusus device ini di dashboard. Jangan pakai token device lain.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
