"""Reproduce the Windows-only fixture behaviour with no mocking."""
import os, subprocess, tempfile, sys
from pathlib import Path
sys.path.insert(0, '.')
import deploy.windows.msix.store_publish as sp

d = Path(tempfile.mkdtemp())
log = d / "cli.log"
script = d / "fake-msstore.py"
script.write_text(
    "#!/usr/bin/env python3\n"
    "import os\nimport sys\nfrom pathlib import Path\n"
    f"log = Path({str(log)!r})\n"
    "sub = sys.argv[1] if len(sys.argv) > 1 else ''\n"
    "action = sys.argv[2] if len(sys.argv) > 2 else ''\n"
    "with log.open('a', encoding='utf-8') as fh:\n"
    "    fh.write(' '.join([sub, action]) + chr(10))\n"
    "was_published = 'publish' in log.read_text(encoding='utf-8').split()\n"
    "fallback = os.environ.get('FAKE_STATUS', 'X')\n"
    "if sub == 'submission' and action == 'status':\n"
    "    key = 'FAKE_POST_STATUS' if was_published else 'FAKE_PRE_STATUS'\n"
    "    print(os.environ.get(key, fallback))\n"
    "elif sub == 'publish':\n"
    "    msg = os.environ.get('FAKE_PUBLISH_STATUS', fallback)\n"
    "    if msg:\n"
    "        print(msg)\n",
    encoding="utf-8",
)
script.chmod(0o755)
os.environ.update({"FAKE_PRE_STATUS": "Submission Status = Published",
                   "FAKE_PUBLISH_STATUS": "", "FAKE_POST_STATUS": "Error!"})

# how the wrapper will invoke it on this platform
prefix = sp._cli_argv(str(script))
print("platform:", os.name, "| prefix:", [Path(p).name if os.sep in p else p for p in prefix])

for label, args in [("pre", ["submission", "status"]),
                    ("publish", ["publish", "x.msix", "-id", "P"]),
                    ("post", ["submission", "status"])]:
    r = subprocess.run(prefix + args, capture_output=True, text=True)
    combined = f"{r.stdout}\n{r.stderr}"
    reading = sp.parse_status(combined)
    print(f"  {label:8} rc={r.returncode} stdout={r.stdout.strip()!r:12} -> {reading.outcome}")
print("log:", log.read_text().replace(chr(10), "|"))
