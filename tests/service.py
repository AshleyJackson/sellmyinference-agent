"""Exercise Linux service installation without changing host startup settings."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    commands = root / "bin"
    commands.mkdir()
    for name in ("systemctl", "loginctl", "id"):
        mock = commands / name
        mock.write_text("""#!/bin/sh
if [ "${0##*/}" = id ]; then echo 1000; exit 0; fi
printf '%s %s\\n' "${0##*/}" "$*" >> "$CALLS"
[ "${FAIL:-}" != "${0##*/}" ]
""")
        mock.chmod(0o755)
    calls = root / "calls"
    config = root / 'instance %n $HOME "1".json'
    env = dict(os.environ, HOME=tmp, XDG_CONFIG_HOME=str(root / "xdg"),
               SMI_CONFIG_FILE=str(config), PATH=f"{commands}:{os.environ['PATH']}", CALLS=str(calls))

    def install(*args, answers="", **overrides):
        return subprocess.run([binary, "install", *args], input=answers, text=True,
                              env={**env, **overrides}, capture_output=True, timeout=5)

    answers = "fixture-only\n" + "\n" * 4
    failed = install(answers=answers, FAIL="loginctl")
    assert failed.returncode != 0 and "Configuration retained" in failed.stderr
    assert calls.read_text().splitlines() == ["loginctl enable-linger"]
    assert json.loads(config.read_text())["SMI_INSTANCE_TOKEN"] == "fixture-only"
    original = config.read_bytes()

    units = root / "xdg/systemd/user"
    for _ in range(2):
        calls.write_text("")
        result = install()
        assert result.returncode == 0, result.stderr
        unit, = units.glob("*.service")
        assert calls.read_text().splitlines() == [
            "loginctl enable-linger", "systemctl --user daemon-reload",
            f"systemctl --user enable {unit.name}", f"systemctl --user enable --now {unit.stem}.timer",
            f"systemctl --user restart {unit.name}"]
        timer=unit.with_suffix(".timer").read_text()
        assert f"Unit={unit.name}" in timer and "OnUnitInactiveSec=15min" in timer
        assert "WantedBy=timers.target" in timer
        assert config.read_bytes() == original
        definition = unit.read_text()
        assert "WantedBy=default.target" in definition and "fixture-only" not in definition
        assert f'ExecStart=":{binary}" service-worker "' in definition
        assert 'instance %%n $HOME \\"1\\".json"' in definition

    other = install(answers=answers, SMI_CONFIG_FILE=str(root / "other.json"))
    assert other.returncode == 0 and len(list(units.glob("*.service"))) == 2
    for fail_command in ("systemctl", "loginctl"):
        assert install(FAIL=fail_command).returncode != 0
    calls.write_text("")
    assert install("--no-service", answers=answers, SMI_CONFIG_FILE=str(root / "manual.json")).returncode == 0
    assert calls.read_text() == ""
print("PASS: boot registration, immediate restart, independent instances, retry and opt-out")
