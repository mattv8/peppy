import os
import pathlib
import pty
import re
import select
import signal
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile

try:
    from tests.dev.stub_commands import install_android_scripts, write_stub
except ModuleNotFoundError:
    from stub_commands import install_android_scripts, write_stub


ROOT = pathlib.Path(__file__).resolve().parents[2]
# Hang guard only: the emulator boot wait expects success, and a loaded machine running modules in parallel can exceed a few seconds.
BOOT_HANG_GUARD_TIMEOUT = 30


def git(directory, *arguments):
    environment = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
    subprocess.run(
        ["git", "-c", "user.name=Test", "-c", "user.email=test@example.test", "-c", "commit.gpgsign=false", *arguments],
        cwd=directory, env=environment, text=True, capture_output=True, check=True,
    )


def write_apk(path, ca=None):
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("AndroidManifest.xml", "synthetic\n")
        if ca is not None:
            archive.writestr("res/raw/peppy_dev_tls_ca.pem", ca)
    return path


class AndroidHelperTests(unittest.TestCase):
    def setUp(self):
        config = tempfile.TemporaryDirectory()
        self.addCleanup(config.cleanup)
        self.config_root = pathlib.Path(config.name)
        (self.config_root / ".env").write_text("DEBUG=false\n")

    def synthetic_root_environment(self, env=None):
        """Point the real checkout's helper at a synthetic config root so the developer's .env and TLS are never read."""
        return {"PEPPY_DEV_CONFIG_ROOT": str(self.config_root)} | (env or {})

    def run_helper(self, *args, env=None):
        return self.run_script(ROOT / "infra/dev/android.sh", *args, env=self.synthetic_root_environment(env))

    def helper_environment(self, env=None):
        values = os.environ.copy()
        for name in (
            "PEPPY_ANDROID_AVD", "PEPPY_ANDROID_SERIAL", "PEPPY_ANDROID_BUILD_BACKEND",
            "RUNNING_IN_CONTAINER", "PEPPY_ANDROID_CONTAINER", "ANDROID_SDK_ROOT",
            "ANDROID_HOME", "ANDROID_NDK_HOME", "JAVA_HOME", "CARGO_TARGET_DIR",
            "PEPPY_ACCEPT_ANDROID_LICENSES", "PEPPY_DEBUG_SERVER", "API_HOST_PORT", "PUBLIC_API_URL",
            "WEB_UI_ENABLED",
            "DEBUG", "PEPPY_DEV_CONFIG_ROOT", "PEPPY_DEV_TLS_DIR", "PEPPY_DEV_TLS_CERT", "PEPPY_SOURCE_TREE",
        ):
            values.pop(name, None)
        values["PEPPY_ANDROID_BUILD_BACKEND"] = "docker"
        values["DEBUG"] = "false"
        values.update(env or {})
        return values

    def run_script(self, script, *args, env=None):
        return subprocess.run(
            ["bash", str(script), *args],
            cwd=script.parents[2], env=self.helper_environment(env), text=True, capture_output=True,
            stdin=subprocess.DEVNULL, timeout=60,
        )

    def test_rejects_unknown_command(self):
        result = self.run_helper("nope")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Usage:", result.stderr)

    def test_deploy_refuses_physical_serial(self):
        result = self.run_helper("deploy", env={"PEPPY_ANDROID_SERIAL": "R58N123"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("emulator", result.stderr.lower())

    def test_container_runner_rejects_unknown_command(self):
        result = subprocess.run(
            ["bash", str(ROOT / "infra/dev/android-container-run.sh"), "nope"],
            cwd=ROOT, text=True, capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Usage:", result.stderr)

    def test_wsl_crlf_emulator_smoke_uses_windows_apk_path_and_requires_tests(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            bin_dir = temp / "bin"
            sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            bin_dir.mkdir()
            log = temp / "adb.log"
            adb = sdk / "platform-tools" / "adb.exe"
            adb.write_text(
                "#!/bin/sh\n"
                "echo \"$@\" >> \"$ADB_LOG\"\n"
                "case \"$*\" in *devices*) printf 'List of devices attached\\nemulator-5554\\tdevice\\r\\n' ;; *getprop*) echo x86_64 ;; *instrument*) printf 'OK (2 tests)\\r\\nINSTRUMENTATION_CODE: -1\\r\\n' ;; esac\n"
            )
            wslpath = bin_dir / "wslpath"
            wslpath.write_text("#!/bin/sh\n[ \"$1\" = -u ] && echo \"$FAKE_SDK\" || echo \"WIN:$2\"\n")
            powershell = bin_dir / "powershell.exe"
            powershell.write_text("#!/bin/sh\nexit 0\n")
            curl = bin_dir / "curl"
            curl.write_text("#!/bin/sh\nexit 0\n")
            for path in (adb, wslpath, powershell, curl):
                path.chmod(0o755)
            artifacts = temp / "artifact path"
            artifacts.mkdir()
            (artifacts / "app-debug.apk").touch()
            (artifacts / "app-debug-androidTest.apk").touch()
            result = self.run_helper(
                "smoke",
                env={
                    "WSL_INTEROP": "1", "ANDROID_SDK_ROOT": r"C:\\Sdk", "FAKE_SDK": str(sdk),
                    "PEPPY_ANDROID_ARTIFACTS": str(artifacts), "ADB_LOG": str(log),
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                },
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("install -r WIN:", log.read_text())

    def test_smoke_rejects_zero_instrumentation_tests(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *getprop*) echo x86_64 ;; *instrument*) printf 'OK (0 tests)\\nINSTRUMENTATION_CODE: -1\\n' ;; esac\n")
            adb.chmod(0o755)
            artifacts = temp / "artifacts"; artifacts.mkdir()
            (artifacts / "app-debug.apk").touch(); (artifacts / "app-debug-androidTest.apk").touch()
            result = self.run_helper("smoke", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_ARTIFACTS": str(artifacts)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("instrumentation smoke failed", result.stderr)

    def test_smoke_accepts_android_success_code_minus_one(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *getprop*) echo x86_64 ;; *instrument*) printf 'OK (1 test)\\nINSTRUMENTATION_CODE: -1\\n' ;; esac\n")
            adb.chmod(0o755)
            artifacts = temp / "artifacts"; artifacts.mkdir()
            (artifacts / "app-debug.apk").touch(); (artifacts / "app-debug-androidTest.apk").touch()
            result = self.run_helper("smoke", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_ARTIFACTS": str(artifacts)})
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_smoke_checks_raw_statuses_and_reports_exclusions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            sdk = root / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text(
                "#!/bin/sh\n"
                "echo \"$*\" >> \"$ADB_LOG\"\n"
                "case \"$*\" in *devices*) echo 'emulator-5554 device' ;; "
                "*getprop*) echo x86_64 ;; *instrument*) "
                "case \"$*\" in *'notClass '*SystemBlocklistAccessTest#writeSmsAppOpAllowsBlocklistReadAndConfirmedUnblock*) ;; "
                "*) printf 'INSTRUMENTATION_STATUS: class=excluded.Test\\nINSTRUMENTATION_STATUS: test=excluded\\nINSTRUMENTATION_STATUS_CODE: -4\\n' ;; esac; "
                "printf '%s\\n' \"$INSTRUMENT_OUTPUT\" ;; esac\n"
            )
            adb.chmod(0o755)
            artifacts = root / "artifacts"
            artifacts.mkdir()
            (artifacts / "app-debug.apk").touch()
            (artifacts / "app-debug-androidTest.apk").touch()
            log = root / "adb.log"
            environment = {
                "ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_ARTIFACTS": str(artifacts),
                "ADB_LOG": str(log),
            }
            passed = "INSTRUMENTATION_STATUS: class=example.Test\nINSTRUMENTATION_STATUS: test=works\nINSTRUMENTATION_STATUS_CODE: 0\nOK (1 test)\nINSTRUMENTATION_CODE: -1"
            for code in (0, -3, -4):
                with self.subTest(code=code):
                    output = passed if code == 0 else passed.replace("STATUS_CODE: 0", f"STATUS_CODE: {code}")
                    result = self.run_helper("smoke", env=environment | {"INSTRUMENT_OUTPUT": output})
                    self.assertEqual(result.returncode == 0, code == 0, result.stderr)
                    if code:
                        self.assertIn("example.Test#works", result.stderr)
                    self.assertIn("excludes dev.peppy.mobile.messagingapp.SystemBlocklistAccessTest#writeSmsAppOpAllowsBlocklistReadAndConfirmedUnblock", result.stdout)
            self.assertIn("-e notClass dev.peppy.mobile.MirroringPermissionFlowTest#", log.read_text())
            self.assertIn("dev.peppy.mobile.messagingapp.SystemBlocklistAccessTest#writeSmsAppOpAllowsBlocklistReadAndConfirmedUnblock", log.read_text())
            result = self.run_helper("smoke", env=environment | {"INSTRUMENT_OUTPUT": passed + "\nFAILURES!!!"})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("instrumentation smoke failed", result.stderr)

    def test_smoke_exclusions_name_existing_device_test_methods(self):
        script = (ROOT / "infra/dev/android.sh").read_text()
        exclusion_list = script.split("local -a excluded_tests=(", 1)[1].split("\n    )", 1)[0]
        entries = exclusion_list.strip().splitlines()
        self.assertTrue(entries, "no smoke exclusions found")
        source_root = ROOT / "apps/android/app/src/androidTest/java"
        for entry in entries:
            match = re.fullmatch(r"\s*'(dev\.peppy\.mobile\.[\w.]+)#(\w+)\|[^']+'\s*", entry)
            self.assertIsNotNone(match, f"invalid smoke exclusion: {entry}")
            class_name, method = match.groups()
            with self.subTest(test=f"{class_name}#{method}"):
                source = source_root / (class_name.replace(".", "/") + ".kt")
                self.assertTrue(source.is_file(), f"missing test class: {source}")
                self.assertRegex(source.read_text(), rf"\bfun\s+{re.escape(method)}\s*\(")

    def test_smoke_stops_before_instrumentation_when_revoke_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            sdk = root / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text(
                "#!/bin/sh\n"
                "echo \"$*\" >> \"$ADB_LOG\"\n"
                "case \"$*\" in *devices*) echo 'emulator-5554 device' ;; "
                "*getprop*) echo x86_64 ;; *'pm revoke'*) exit 1 ;; esac\n"
            )
            adb.chmod(0o755)
            artifacts = root / "artifacts"
            artifacts.mkdir()
            (artifacts / "app-debug.apk").touch()
            (artifacts / "app-debug-androidTest.apk").touch()
            log = root / "adb.log"
            result = self.run_helper("smoke", env={
                "ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_ARTIFACTS": str(artifacts),
                "ADB_LOG": str(log),
            })
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("could not revoke READ_SMS for instrumentation smoke", result.stderr)
            self.assertNotIn("am instrument", log.read_text())

    def test_wsl_health_uses_windows_powershell_not_linux_curl(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); bin_dir = temp / "bin"; sdk = temp / "sdk"
            bin_dir.mkdir(); (sdk / "platform-tools").mkdir(parents=True)
            log = temp / "powershell.log"
            adb = sdk / "platform-tools" / "adb.exe"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *getprop*) echo x86_64 ;; esac\n")
            wslpath = bin_dir / "wslpath"; wslpath.write_text("#!/bin/sh\n[ \"$1\" = -u ] && echo \"$FAKE_SDK\" || echo \"WIN:$2\"\n")
            powershell = bin_dir / "powershell.exe"; powershell.write_text("#!/bin/sh\necho \"$@\" > \"$POWERSHELL_LOG\"\nprintf '%s' \"$WSLENV\" | grep -q 'PEPPY_HEALTH_URL/w'\n")
            curl = bin_dir / "curl"; curl.write_text("#!/bin/sh\nexit 99\n")
            for path in (adb, wslpath, powershell, curl): path.chmod(0o755)
            artifacts = temp / "artifacts"; artifacts.mkdir(); (artifacts / "app-debug.apk").touch()
            result = self.run_helper("deploy", env={"WSL_INTEROP": "1", "ANDROID_SDK_ROOT": r"C:\\Sdk", "FAKE_SDK": str(sdk), "POWERSHELL_LOG": str(log), "PEPPY_ANDROID_ARTIFACTS": str(artifacts), "PATH": f"{bin_dir}:{os.environ['PATH']}"})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("curl.exe --fail", log.read_text())

    def test_wsl_https_health_uses_ca_and_best_effort_revocation(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); repo = temp / "repo"; script = install_android_scripts(repo)
            (repo / ".env").write_text("DEBUG=true\n")
            sdk = temp / "sdk"; tools = temp / "bin"; tools.mkdir(); (sdk / "platform-tools").mkdir(parents=True)
            log = temp / "powershell.log"; artifacts = temp / "artifacts"; artifacts.mkdir(); (artifacts / "app-sideload.apk").touch()
            adb = sdk / "platform-tools/adb.exe"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *getprop*) echo x86_64 ;; esac\n")
            wslpath = tools / "wslpath"; wslpath.write_text("#!/bin/sh\n[ \"$1\" = -u ] && echo \"$FAKE_SDK\" || echo \"WIN:$2\"\n")
            powershell = tools / "powershell.exe"; powershell.write_text("#!/bin/sh\nprintf '%s|%s|%s|%s\\n' \"$PEPPY_HEALTH_URL\" \"$PEPPY_TLS_CERT\" \"$WSLENV\" \"$*\" > \"$POWERSHELL_LOG\"\n")
            for path in (adb, wslpath, powershell): path.chmod(0o755)
            result = self.run_script(script, "deploy", env={"DEBUG": "true", "WSL_INTEROP": "1", "ANDROID_SDK_ROOT": r"C:\\Sdk", "FAKE_SDK": str(sdk), "POWERSHELL_LOG": str(log), "PEPPY_ANDROID_ARTIFACTS": str(artifacts), "PEPPY_ANDROID_BUILD_VARIANT": "sideload", "PEPPY_DEV_TLS_DIR": str(temp / "tls"), "PATH": f"{tools}:{os.environ['PATH']}"})
            self.assertEqual(result.returncode, 0, result.stderr)
            command = log.read_text()
            self.assertIn("https://127.0.0.1:7000/healthz", command)
            self.assertIn(f"WIN:{(temp / 'tls' / 'ca.pem').resolve()}", command)
            self.assertIn("PEPPY_HEALTH_URL/w:PEPPY_TLS_CERT/w", command)
            self.assertIn("--ssl-revoke-best-effort", command)
            self.assertIn("--cacert", command)

    def test_emulator_timeout_terminates_only_started_process(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "emulator.log"
            term_received = temp / "term-received"
            allow_exit = temp / "allow-exit"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && echo 'List of devices attached'\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text(
                "#!/bin/sh\n"
                "if [ \"$1\" = -list-avds ]; then echo test-avd; exit; fi\n"
                "echo started >> \"$EMULATOR_LOG\"\n"
                "trap 'touch \"$TERM_RECEIVED\"; while [ ! -e \"$ALLOW_EXIT\" ]; do sleep 0.01; done; echo stopped >> \"$EMULATOR_LOG\"; exit' TERM\n"
                "sleep 30 & wait\n"
            )
            adb.chmod(0o755); emulator.chmod(0o755)
            values = {
                "ANDROID_SDK_ROOT": str(sdk),
                "PEPPY_ANDROID_AVD": "test-avd",
                "PEPPY_ANDROID_BOOT_TIMEOUT": "1",
                "EMULATOR_LOG": str(log),
                "TERM_RECEIVED": str(term_received),
                "ALLOW_EXIT": str(allow_exit),
                "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"),
            }
            process = subprocess.Popen(
                ["bash", str(ROOT / "infra/dev/android.sh"), "emulator"],
                cwd=ROOT,
                env=self.helper_environment(self.synthetic_root_environment(values)),
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            try:
                deadline = time.monotonic() + 10
                while not term_received.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                received_term = term_received.exists()
                returned_before_emulator_exit = process.poll() is not None
            finally:
                allow_exit.touch()
            stdout, stderr = process.communicate(timeout=10)
            self.assertTrue(received_term, "emulator did not receive TERM")
            self.assertFalse(returned_before_emulator_exit, "helper returned before its emulator exited")
            self.assertNotEqual(process.returncode, 0, stdout)
            self.assertIn("did not appear", stderr)
            self.assertNotIn(".opencode", stderr)
            self.assertIn("stopped", log.read_text())

    def test_emulator_timeout_never_kills_preexisting_other_avd(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "adb.log"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *ro.boot.qemu.avd_name*) echo other-avd ;; esac\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && { echo test-avd; exit; }\ntrap 'exit' TERM\nsleep 30 & wait\n")
            adb.chmod(0o755); emulator.chmod(0o755)
            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_AVD": "test-avd", "PEPPY_ANDROID_BOOT_TIMEOUT": "1", "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"), "ADB_LOG": str(log)})
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("-s emulator-5554 emu kill", log.read_text())

    def test_emulator_reuses_sole_running_avd_without_local_metadata_or_spawn(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "tools.log"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$TOOLS_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *ro.boot.qemu.avd_name*) echo remote-avd ;; *sys.boot_completed*) echo 1 ;; esac\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\necho \"emulator $@\" >> \"$TOOLS_LOG\"\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "TOOLS_LOG": str(log)})
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = log.read_text()
            self.assertNotIn("emulator -list-avds", calls)
            self.assertNotIn("emulator -avd", calls)
            self.assertNotIn("emu kill", calls)

    def test_emulator_reuses_explicit_running_serial_without_local_avd_metadata(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "tools.log"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$TOOLS_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *ro.boot.qemu.avd_name*) echo remote-avd ;; *sys.boot_completed*) echo 1 ;; esac\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\necho \"emulator $@\" >> \"$TOOLS_LOG\"\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_SERIAL": "emulator-5554", "TOOLS_LOG": str(log)})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("emulator -list-avds", log.read_text())

    def test_emulator_rejects_empty_reported_running_avd_name(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *ro.boot.qemu.avd_name*) true ;; esac\n")
            adb.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("did not report an AVD name", result.stderr)

    def test_emulator_rejects_physical_explicit_serial(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && true\n")
            adb.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_SERIAL": "physical-123"})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("refusing physical device", result.stderr)

    def test_emulator_refuses_ambiguous_running_emulators_without_avd_override(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && printf 'emulator-5554 device\\nemulator-5556 device\\n'\n")
            adb.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("PEPPY_ANDROID_SERIAL", result.stderr)

    def test_emulator_starts_sole_configured_avd_when_none_is_running(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; state = temp / "started"; log = temp / "tools.log"; pid_path = temp / "emulator.pid"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$TOOLS_LOG\"\ncase \"$*\" in *devices*) [ -f \"$STARTED\" ] && echo 'emulator-5554 device' ;; *ro.boot.qemu.avd_name*) echo sole-avd ;; *sys.boot_completed*) echo 1 ;; esac\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && { echo sole-avd; exit; }\necho \"$@\" >> \"$TOOLS_LOG\"\necho \"$$\" > \"$EMULATOR_PID\"\ntouch \"$STARTED\"\nexec sleep 30\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            try:
                result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "STARTED": str(state), "TOOLS_LOG": str(log), "EMULATOR_PID": str(pid_path), "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts")})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("-avd sole-avd", log.read_text())
            finally:
                if pid_path.exists():
                    try:
                        os.kill(int(pid_path.read_text()), 15)
                    except ProcessLookupError:
                        pass

    def test_emulator_survives_controlling_terminal_close_after_ready(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; state = temp / "started"; pid_path = temp / "emulator.pid"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text(
                "#!/bin/sh\ncase \"$*\" in\n"
                "  *devices*) [ -f \"$STARTED\" ] && echo 'emulator-5554 device' ;;\n"
                "  *ro.boot.qemu.avd_name*) echo test-avd ;;\n"
                "  *sys.boot_completed*) echo 1 ;;\nesac\n"
            )
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text(
                f"#!{sys.executable}\n"
                "import os, signal, sys\n"
                "if sys.argv[1:] == ['-list-avds']:\n    print('test-avd')\n    raise SystemExit\n"
                "open(os.environ['EMULATOR_PID'], 'w').write(str(os.getpid()))\n"
                "open(os.environ['STARTED'], 'w').close()\n"
                "def raise_(signum):\n    raise SystemExit(128 + signum)\n"
                "signal.signal(signal.SIGHUP, lambda *_: raise_(signal.SIGHUP))\n"
                "def wait():\n    signal.pause(); wait()\n"
                "wait()\n"
            )
            adb.chmod(0o755); emulator.chmod(0o755)
            env = os.environ.copy()
            for name in ("ANDROID_HOME", "ANDROID_SDK_ROOT", "PEPPY_ANDROID_SERIAL", "PEPPY_ANDROID_AVD", "PEPPY_ANDROID_BOOT_TIMEOUT", "PEPPY_ANDROID_ARTIFACTS"):
                env.pop(name, None)
            env.update(self.synthetic_root_environment({"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_AVD": "test-avd", "PEPPY_ANDROID_BOOT_TIMEOUT": str(BOOT_HANG_GUARD_TIMEOUT), "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"), "STARTED": str(state), "EMULATOR_PID": str(pid_path)}))
            child, terminal = pty.fork()
            if child == 0:
                os.execvpe("bash", ["bash", str(ROOT / "infra/dev/android.sh"), "emulator"], env)
            output = ""
            deadline = time.monotonic() + 2 * BOOT_HANG_GUARD_TIMEOUT
            try:
                while "Android emulator ready:" not in output:
                    remaining = deadline - time.monotonic()
                    self.assertGreater(remaining, 0, "helper did not report emulator readiness before the PTY deadline")
                    readable, _, _ = select.select([terminal], [], [], min(remaining, 5))
                    self.assertTrue(readable, "helper did not report emulator readiness")
                    output += os.read(terminal, 4096).decode(errors="replace")
                self.assertTrue(pid_path.exists())
                emulator_pid = int(pid_path.read_text())
                os.close(terminal)
                terminal = None
                select.select([], [], [], 0.2)
                os.kill(emulator_pid, 0)
            finally:
                if terminal is not None:
                    os.close(terminal)
                if pid_path.exists():
                    try:
                        os.kill(int(pid_path.read_text()), signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                os.waitpid(child, 0)

    def test_wsl_timeout_uses_native_identity_helper_without_killing_serial(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; tools = temp / "bin"
            state = temp / "started"; adb_log = temp / "adb.log"; process_log = temp / "process.log"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir(); tools.mkdir()
            adb = sdk / "platform-tools" / "adb.exe"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncase \"$*\" in *devices*) [ -f \"$STARTED\" ] && echo 'emulator-5556 device' ;; *ro.boot.qemu.avd_name*) echo target-avd ;; *sys.boot_completed*) echo 0 ;; esac\n")
            emulator = sdk / "emulator" / "emulator.exe"
            emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && echo target-avd\n")
            wslpath = tools / "wslpath"
            wslpath.write_text("#!/bin/sh\n[ \"$1\" = -u ] && echo \"$FAKE_SDK\" || echo \"WIN:$2\"\n")
            powershell = tools / "powershell.exe"
            powershell.write_text("#!/bin/sh\necho \"$@\" >> \"$PROCESS_LOG\"\ncase \"$*\" in *'-Action start'*) touch \"$STARTED\"; echo '123|456' ;; esac\n")
            for path in (adb, emulator, wslpath, powershell): path.chmod(0o755)

            result = self.run_helper("emulator", env={
                "WSL_INTEROP": "1", "ANDROID_SDK_ROOT": r"C:\\Sdk", "FAKE_SDK": str(sdk),
                "PEPPY_ANDROID_AVD": "target-avd", "PEPPY_ANDROID_BOOT_TIMEOUT": "1",
                "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"), "STARTED": str(state),
                "ADB_LOG": str(adb_log), "PROCESS_LOG": str(process_log),
                "PATH": f"{tools}:{os.environ['PATH']}",
            })
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("emu kill", adb_log.read_text())
            self.assertIn("-Action stop", process_log.read_text())
            self.assertIn("-ProcessId 123 -StartedAt 456", process_log.read_text())

    def test_emulator_requires_one_configured_avd_when_none_is_running(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"; adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && true\n")
            emulator = sdk / "emulator" / "emulator"; emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && exit\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("PEPPY_ANDROID_AVD", result.stderr)

    def test_emulator_refuses_ambiguous_configured_avds_when_none_is_running(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"; adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && true\n")
            emulator = sdk / "emulator" / "emulator"; emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && printf 'first\\nsecond\\n'\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("PEPPY_ANDROID_AVD", result.stderr)

    def test_emulator_rejects_unknown_explicit_avd_when_not_running(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"; adb.write_text("#!/bin/sh\n[ \"$1\" = devices ] && true\n")
            emulator = sdk / "emulator" / "emulator"; emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && echo another-avd\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_AVD": "missing-avd"})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("does not exist", result.stderr)

    def test_emulator_exited_launcher_never_claims_or_kills_new_same_avd_serial(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; state = temp / "started"; count_path = temp / "adb-count"; fifo = temp / "exit"; done_fifo = temp / "exit-done"; exited = temp / "exited"; log = temp / "adb.log"
            os.mkfifo(fifo)
            os.mkfifo(done_fifo)
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text(
                "#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncount=0\n[ -f \"$ADB_COUNT\" ] && count=$(cat \"$ADB_COUNT\")\ncount=$((count + 1))\necho \"$count\" > \"$ADB_COUNT\"\n"
                "case \"$*\" in\n"
                "  *devices*) if [ \"$count\" -ge 4 ]; then echo 'emulator-5556 device'; else echo 'emulator-5554 offline'; fi ;;\n"
                "  *ro.boot.qemu.avd_name*) printf x > \"$EXIT_FIFO\"; read ignored < \"$EXIT_DONE_FIFO\"; echo race-avd ;;\n"
                "esac\n"
            )
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && { echo race-avd; exit; }\ntouch \"$STARTED\"\nread ignored < \"$EXIT_FIFO\"\ntouch \"$EXITED\"\nprintf x > \"$EXIT_DONE_FIFO\"\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "STARTED": str(state), "ADB_COUNT": str(count_path), "EXIT_FIFO": str(fifo), "EXIT_DONE_FIFO": str(done_fifo), "EXITED": str(exited), "ADB_LOG": str(log), "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"), "PEPPY_ANDROID_BOOT_TIMEOUT": str(BOOT_HANG_GUARD_TIMEOUT)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("process exited", result.stderr)
            self.assertNotIn("emu kill", log.read_text())

    def test_emulator_never_claims_or_kills_preexisting_offline_serial(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "adb.log"; state = temp / "started"; count_path = temp / "adb-count"; ready = temp / "ready"
            os.mkfifo(ready)
            (sdk / "platform-tools").mkdir(parents=True); (sdk / "emulator").mkdir()
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncount=0\n[ -f \"$ADB_COUNT\" ] && count=$(cat \"$ADB_COUNT\")\ncount=$((count + 1))\necho \"$count\" > \"$ADB_COUNT\"\ncase \"$*\" in *devices*) if [ \"$count\" -eq 4 ]; then read ready < \"$READY_FIFO\"; fi; if [ -f \"$STARTED\" ]; then echo 'emulator-5554 device'; else echo 'emulator-5554 offline'; fi ;; *ro.boot.qemu.avd_name*) echo test-avd ;; *sys.boot_completed*) echo 0 ;; esac\n")
            emulator = sdk / "emulator" / "emulator"
            emulator.write_text("#!/bin/sh\n[ \"$1\" = -list-avds ] && { echo test-avd; exit; }\ntouch \"$STARTED\"\nprintf 'ready\\n' > \"$READY_FIFO\"\nexec sleep 30\n")
            adb.chmod(0o755); emulator.chmod(0o755)

            result = self.run_helper("emulator", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_BOOT_TIMEOUT": "1", "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"), "ADB_LOG": str(log), "STARTED": str(state), "ADB_COUNT": str(count_path), "READY_FIFO": str(ready)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("did not appear", result.stderr)
            self.assertNotIn("-s emulator-5554 emu kill", log.read_text())

    def test_host_tool_missing_is_actionable(self):
        with tempfile.TemporaryDirectory() as temp:
            result = self.run_helper("deploy", env={"ANDROID_SDK_ROOT": temp})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Android SDK tool is missing", result.stderr)

    def test_host_build_prepares_android_cache_volumes(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); bin_dir = temp / "bin"; bin_dir.mkdir(); log = temp / "docker.log"
            repo = temp / "repo"; script = install_android_scripts(repo)
            (repo / ".env").write_text("synthetic=1\n")
            docker = bin_dir / "docker"
            docker.write_text("#!/bin/sh\nprintf 'destination=<%s>\\n' \"$PEPPY_ANDROID_CONTAINER_ARTIFACTS\" >> \"$DOCKER_LOG\"\nprintf 'argument=<%s>\\n' \"$@\" >> \"$DOCKER_LOG\"\nexit 0\n")
            docker.chmod(0o755)
            artifacts = temp / "artifact path"
            env = {"PATH": f"{bin_dir}:{os.environ['PATH']}", "DOCKER_LOG": str(log), "PEPPY_ANDROID_ARTIFACTS": str(artifacts)}
            result = self.run_script(script, "build", env=env)
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = log.read_text()
            for volume in ("android-sdk", "android-gradle", "android-cargo", "android-target", "android-debug-keystore"):
                self.assertIn(f"argument=<peppy-{volume}-", calls)
            self.assertIn("destination=</artifacts/android>", calls)
            self.assertIn(f"argument=<{artifacts}:/artifacts/android>", calls)
            self.assertIn("argument=<-v>", calls)
            self.assertIn("argument=<android>", calls)
            self.assertIn("argument=<build>", calls)

    def test_host_docker_build_passes_selected_source_tree_with_spaces_to_compose(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            bin_dir = temp / "bin"
            bin_dir.mkdir()
            repo = temp / "caller"
            script = install_android_scripts(repo)
            (repo / ".env").write_text("synthetic=1\n")
            source = temp / "selected source"
            source.mkdir()
            log = temp / "docker.log"
            docker = bin_dir / "docker"
            docker.write_text("#!/bin/sh\nprintf '%s|%s\\n' \"$PEPPY_SOURCE_TREE\" \"$*\" >> \"$DOCKER_LOG\"\n")
            docker.chmod(0o755)

            result = self.run_script(
                script,
                "build",
                env={
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                    "DOCKER_LOG": str(log),
                    "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"),
                    "PEPPY_SOURCE_TREE": str(source),
                },
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn(f"{source}|compose", log.read_text())

    def test_host_build_missing_env_has_setup_hint(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); bin_dir = temp / "bin"; bin_dir.mkdir()
            repo = temp / "repo"; script = install_android_scripts(repo)
            docker = bin_dir / "docker"; docker.write_text("#!/bin/sh\nexit 0\n"); docker.chmod(0o755)
            result = self.run_script(script, "build", env={"PATH": f"{bin_dir}:{os.environ['PATH']}", "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts")})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("dev-setup", result.stderr)

    def test_open_launches_selected_emulator_after_abi_and_reverse(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "adb.log"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5556 device';; *getprop*) echo x86_64;; *'am start'*) printf 'Status: ok\\r\\nActivity: dev.peppy.mobile/.MainActivity\\r\\n';; esac\n")
            adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_SERIAL": "emulator-5556", "ADB_LOG": str(log)})
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = log.read_text()
            self.assertIn("reverse tcp:7000 tcp:7000", calls)
            self.assertIn("shell am start -W -n dev.peppy.mobile/.MainActivity", calls)

    def test_open_uses_configured_development_port_by_default(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            repo = temp / "repo"
            script = install_android_scripts(repo)
            (repo / ".env").write_text("API_HOST_PORT=7100\nPUBLIC_API_URL=http://127.0.0.1:7100\n")
            sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            log = temp / "adb.log"
            adb = sdk / "platform-tools/adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5554 device';; *getprop*) echo x86_64;; *'am start'*) echo 'Status: ok';; esac\n")
            adb.chmod(0o755)
            result = self.run_script(script, "open", env={"ANDROID_SDK_ROOT": str(sdk), "ADB_LOG": str(log), "PEPPY_DEBUG_SERVER": ""})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("reverse tcp:7100 tcp:7100", log.read_text())

    def test_open_refuses_am_error_even_when_adb_exits_zero(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device';; *getprop*) echo arm64-v8a;; *'am start'*) printf 'Error: Type 3\\n';; esac\n")
            adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("launch failed", result.stderr)

    def test_open_refuses_nonzero_adb_start(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device';; *getprop*) echo x86_64;; *'am start'*) echo launch-output; exit 1;; esac\n")
            adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("launch failed", result.stderr)

    def test_open_refuses_missing_success_status_when_adb_exits_zero(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device';; *getprop*) echo x86_64;; *'am start'*) true;; esac\n")
            adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("launch failed", result.stderr)

    def test_open_rejects_unsupported_abi_before_reverse_or_launch(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "adb.log"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\necho \"$@\" >> \"$ADB_LOG\"\ncase \"$*\" in *devices*) echo 'emulator-5554 device';; *getprop*) echo armeabi-v7a;; esac\n")
            adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk), "ADB_LOG": str(log)})
            self.assertNotEqual(result.returncode, 0)
            calls = log.read_text()
            self.assertNotIn("reverse", calls)
            self.assertNotIn("am start", calls)

    def test_open_refuses_physical_serial_before_calling_adb(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp); sdk = temp / "sdk"; log = temp / "adb.log"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"; adb.write_text("#!/bin/sh\necho called >> \"$ADB_LOG\"\n") ; adb.chmod(0o755)
            result = self.run_helper("open", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_SERIAL": "device-1", "ADB_LOG": str(log)})
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(log.exists())

    def create_deploy_fixture(self, temp, install_fails=False):
        temp = pathlib.Path(temp)
        sdk = temp / "sdk"
        artifacts = temp / "artifacts"
        app_data = temp / "app-data"
        log = temp / "adb.log"
        (sdk / "platform-tools").mkdir(parents=True)
        artifacts.mkdir()
        app_data.mkdir()
        (artifacts / "app-debug.apk").touch()
        (app_data / "synthetic-state.txt").write_text("synthetic-user-state\n")
        adb = sdk / "platform-tools" / "adb"
        adb.write_text(
            "#!/bin/sh\n"
            "echo \"$@\" >> \"$ADB_LOG\"\n"
            "case \"$*\" in\n"
            "  *devices*) echo 'emulator-5554 device' ;;\n"
            "  *getprop*) echo x86_64 ;;\n"
            "  *uninstall*|*'pm clear'*) rm -f \"$APP_DATA/synthetic-state.txt\" ;;\n"
            "  *'install -r'*) if [ -n \"$INSTALL_FAILS\" ]; then echo 'Failure [INSTALL_FAILED_VERSION_DOWNGRADE]'; exit 1; fi ;;\n"
            "esac\n"
        )
        adb.chmod(0o755)
        return {
            "app_data": app_data,
            "log": log,
            "env": {
                "ANDROID_SDK_ROOT": str(sdk),
                "PEPPY_ANDROID_ARTIFACTS": str(artifacts),
                "ADB_LOG": str(log),
                "APP_DATA": str(app_data),
                "INSTALL_FAILS": "1" if install_fails else "",
            },
        }

    def test_repeat_deploy_replaces_in_place_and_preserves_synthetic_state(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_deploy_fixture(temp)
            for _ in range(2):
                result = self.run_helper("deploy", env=fixture["env"])
                self.assertEqual(result.returncode, 0, result.stderr)

            calls = fixture["log"].read_text().splitlines()
            installs = [call for call in calls if " install " in call]
            self.assertEqual(len(installs), 2)
            self.assertTrue(all("install -r" in call for call in installs))
            self.assertFalse(any("uninstall" in call or "pm clear" in call for call in calls))
            self.assertEqual((fixture["app_data"] / "synthetic-state.txt").read_text(), "synthetic-user-state\n")

    def test_install_failure_exits_without_uninstall_clear_or_retry(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_deploy_fixture(temp, install_fails=True)
            result = self.run_helper("deploy", env=fixture["env"])

            self.assertNotEqual(result.returncode, 0)
            calls = fixture["log"].read_text().splitlines()
            installs = [call for call in calls if " install " in call]
            self.assertEqual(len(installs), 1)
            self.assertTrue(all("install -r" in call for call in installs))
            self.assertFalse(any("uninstall" in call or "pm clear" in call for call in calls))
            self.assertEqual((fixture["app_data"] / "synthetic-state.txt").read_text(), "synthetic-user-state\n")

    def create_debug_tls_deploy_fixture(self, temp, embed_debug_ca=True, with_test_apk=False, linked_worktree=False):
        """Copy the helpers into a checkout with DEBUG=true; the APK embeds the current CA unless embed_debug_ca is false."""
        temp = pathlib.Path(temp)
        tools = temp / "bin"
        tools.mkdir()
        sdk = temp / "sdk"
        (sdk / "platform-tools").mkdir(parents=True)
        artifacts = temp / "artifacts"
        artifacts.mkdir()
        if linked_worktree:
            primary = temp / "primary"
            repo = temp / "linked"
            primary.mkdir()
            git(primary, "init", "-q")
            git(primary, "commit", "-q", "--allow-empty", "-m", "synthetic")
            (primary / ".env").write_text("DEBUG=true\n")
            git(primary, "worktree", "add", "-q", "--detach", str(repo))
            environment_override = {}
        else:
            repo = temp / "repo"
            repo.mkdir()
            (repo / ".env").write_text("DEBUG=true\n")
            environment_override = {"PEPPY_DEV_TLS_DIR": str(temp / "tls")}
        script = repo / "infra/dev/android.sh"
        script.parent.mkdir(parents=True, exist_ok=True)
        for name in ("android.sh", "dev_tls.py", "dev_port.py"):
            shutil.copy(ROOT / "infra/dev" / name, script.parent / name)
        log = temp / "adb.log"
        curl_log = temp / "curl.log"
        adb = sdk / "platform-tools" / "adb"
        adb.write_text(
            "#!/bin/sh\n"
            "echo \"$@\" >> \"$ADB_LOG\"\n"
            "case \"$*\" in\n"
            "  *devices*) echo 'emulator-5554 device' ;;\n"
            "  *getprop*) echo x86_64 ;;\n"
            "esac\n"
        )
        adb.chmod(0o755)
        curl = tools / "curl"
        curl.write_text("#!/bin/sh\necho \"$@\" >> \"$CURL_LOG\"\nexit 0\n")
        curl.chmod(0o755)
        env = {
            "DEBUG": "true",
            "ADB_LOG": str(log),
            "ANDROID_SDK_ROOT": str(sdk),
            "CURL_LOG": str(curl_log),
            "PATH": f"{tools}:{os.environ['PATH']}",
            "PEPPY_ANDROID_ARTIFACTS": str(artifacts),
        } | environment_override
        dev_tls = script.parent / "dev_tls.py"
        subprocess.run(
            ["python3", str(dev_tls), "prepare"], cwd=repo, text=True, capture_output=True, check=True,
            env=self.helper_environment(env),
        )
        ca_path = subprocess.run(
            ["python3", str(dev_tls), "ca-path"], cwd=repo, text=True, capture_output=True, check=True,
            env=self.helper_environment(env),
        ).stdout.strip()
        write_apk(artifacts / "app-debug.apk", pathlib.Path(ca_path).read_bytes() if embed_debug_ca else None)
        if with_test_apk:
            (artifacts / "app-debug-androidTest.apk").touch()
        return {"script": script, "env": env, "log": log, "curl_log": curl_log, "ca_path": ca_path}

    def test_deploy_refuses_caless_apk_when_debug_enabled(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp, embed_debug_ca=False)
            result = self.run_script(fixture["script"], "deploy", env=fixture["env"])

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Rebuild and open", result.stderr)
            self.assertNotIn("install", fixture["log"].read_text())

    def test_deploy_installs_apk_embedding_current_debug_ca(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp)
            result = self.run_script(fixture["script"], "deploy", env=fixture["env"])

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("install -r", fixture["log"].read_text())

    def test_sideload_deploy_skips_the_debug_ca_check_it_can_never_satisfy(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp, embed_debug_ca=False)
            write_apk(pathlib.Path(temp) / "artifacts/app-sideload.apk")
            result = self.run_script(
                fixture["script"], "deploy", env=fixture["env"] | {"PEPPY_ANDROID_BUILD_VARIANT": "sideload"},
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("install -r", fixture["log"].read_text())

    def test_smoke_refuses_caless_apk_when_debug_enabled(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp, embed_debug_ca=False, with_test_apk=True)
            result = self.run_script(fixture["script"], "smoke", env=fixture["env"])

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Rebuild and open", result.stderr)
            self.assertNotIn("install", fixture["log"].read_text())

    def test_linked_worktree_deploy_uses_primary_checkout_tls_and_verifies_apk(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp, linked_worktree=True)
            primary_ca = (pathlib.Path(temp) / "primary/.opencode/dev/tls/ca.pem").resolve()
            self.assertEqual(pathlib.Path(fixture["ca_path"]), primary_ca)
            result = self.run_script(fixture["script"], "deploy", env=fixture["env"])

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("install -r", fixture["log"].read_text())
            self.assertIn(str(primary_ca), fixture["curl_log"].read_text())

    def test_linked_worktree_deploy_refuses_caless_apk_before_install(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_debug_tls_deploy_fixture(temp, embed_debug_ca=False, linked_worktree=True)
            result = self.run_script(fixture["script"], "deploy", env=fixture["env"])

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Rebuild and open", result.stderr)
            self.assertNotIn("install", fixture["log"].read_text())

    def create_android_fixture(self, temp, include_test_apk=False, gradle_exit_code=0):
        temp = pathlib.Path(temp)
        bin_dir = temp / "bin"
        bin_dir.mkdir()
        artifacts = temp / "artifacts"
        artifacts.mkdir()
        repo = temp / "repo"
        script = install_android_scripts(repo)
        gradle_log = temp / "gradle.log"
        verify_log = temp / "verify.log"

        sdkmanager = bin_dir / "sdkmanager"
        write_stub(sdkmanager, "exit 0\n")

        gradlew = repo / "apps/android/gradlew"
        gradlew.parent.mkdir(parents=True)
        gradle_script = "echo \"$@\" >> \"$GRADLE_LOG\"\n"
        if gradle_exit_code == 0:
            gradle_script += (
                "root=$(cd \"$(dirname \"$0\")/../..\" && pwd)\n"
                "mkdir -p \"$root/apps/android/app/build/outputs/apk/debug\"\n"
                "touch \"$root/apps/android/app/build/outputs/apk/debug/app-debug.apk\"\n"
                "if printf '%s\\n' \"$*\" | grep -q assembleSideload; then\n"
                "  mkdir -p \"$root/apps/android/app/build/outputs/apk/sideload\"\n"
                "  touch \"$root/apps/android/app/build/outputs/apk/sideload/app-sideload.apk\"\n"
                "fi\n"
            )
            if include_test_apk:
                gradle_script += (
                    "mkdir -p \"$root/apps/android/app/build/outputs/apk/androidTest/debug\"\n"
                    "touch \"$root/apps/android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk\"\n"
                )
        write_stub(gradlew, f"{gradle_script}exit {gradle_exit_code}\n")

        verifier = repo / "infra/compose/verify-android-native.sh"
        write_stub(verifier, "echo verify >> \"$VERIFY_LOG\"\n")

        return {
            "artifacts": artifacts,
            "gradle_log": gradle_log,
            "script": script,
            "verify_log": verify_log,
            "env": {
                "ANDROID_NDK_HOME": "/fake/ndk",
                "GRADLE_LOG": str(gradle_log),
                "PATH": f"{bin_dir}:{os.environ['PATH']}",
                "PEPPY_ACCEPT_ANDROID_LICENSES": "1",
                "PEPPY_ANDROID_ARTIFACTS": str(artifacts),
                "PEPPY_ANDROID_CONTAINER": "0",
                "RUNNING_IN_CONTAINER": "1",
                "VERIFY_LOG": str(verify_log),
            },
        }

    def test_container_build_executes_app_only_gradle_task(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp)
            result = self.run_script(fixture["script"], "build", env=fixture["env"])

            self.assertEqual(result.returncode, 0, result.stderr)
            gradle_calls = fixture["gradle_log"].read_text()
            self.assertIn("assembleDebug", gradle_calls)
            self.assertNotIn("assembleDebugAndroidTest", gradle_calls)
            self.assertNotIn("jvm-smoke", gradle_calls)
            self.assertNotIn("testDebugUnitTest", gradle_calls)
            self.assertNotIn("lintDebug", gradle_calls)
            self.assertEqual(fixture["verify_log"].read_text(), "verify\n")
            self.assertTrue((fixture["artifacts"] / "app-debug.apk").exists())
            self.assertFalse((fixture["artifacts"] / "app-debug-androidTest.apk").exists())

    def test_container_build_selects_the_explicit_sideload_variant(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp)
            result = self.run_script(
                fixture["script"], "build",
                env=fixture["env"] | {"PEPPY_ANDROID_BUILD_VARIANT": "sideload"},
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            gradle_calls = fixture["gradle_log"].read_text()
            self.assertIn("assembleSideload", gradle_calls)
            self.assertIn("-PpeppySideloadDebugSigning=true", gradle_calls)
            self.assertNotIn("assembleDebug", gradle_calls)
            self.assertTrue((fixture["artifacts"] / "app-sideload.apk").exists())
            self.assertFalse((fixture["artifacts"] / "app-debug.apk").exists())

    def test_android_compose_forwards_the_explicit_build_variant(self):
        compose_file = ROOT / "infra/compose/compose.dev.yml"
        self.assertIn(
            "PEPPY_ANDROID_BUILD_VARIANT: ${PEPPY_ANDROID_BUILD_VARIANT:-debug}",
            compose_file.read_text(),
        )

    def test_container_build_forwards_validated_variant_over_dotenv(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            repo = temp / "repo"
            script = install_android_scripts(repo)
            (repo / ".env").write_text("PEPPY_ANDROID_BUILD_VARIANT=debug\n")
            tools = temp / "bin"
            tools.mkdir()
            log = temp / "docker.log"
            docker = tools / "docker"
            docker.write_text("#!/bin/sh\nprintf '%s|%s\\n' \"$PEPPY_ANDROID_BUILD_VARIANT\" \"$*\" >> \"$DOCKER_LOG\"\n")
            docker.chmod(0o755)

            result = self.run_script(
                script, "build",
                env={
                    "PATH": f"{tools}:{os.environ['PATH']}",
                    "DOCKER_LOG": str(log),
                    "PEPPY_ANDROID_ARTIFACTS": str(temp / "artifacts"),
                    "PEPPY_ANDROID_BUILD_VARIANT": "sideload",
                },
            )

            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(all(line.startswith("sideload|") for line in log.read_text().splitlines()))

    def test_sideload_test_rejects_before_starting_a_backend(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp)
            result = self.run_script(
                fixture["script"], "test",
                env=fixture["env"] | {"PEPPY_ANDROID_BUILD_VARIANT": "sideload"},
            )

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("supports build only", result.stderr)
            self.assertFalse(fixture["gradle_log"].exists())
            self.assertFalse(fixture["verify_log"].exists())

    def test_sideload_smoke_rejects_before_adb_access(self):
        result = self.run_helper("smoke", env={"PEPPY_ANDROID_BUILD_VARIANT": "sideload"})

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("supports build only", result.stderr)

    def test_run_fast_validates_default_and_sideload_build_variants(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            repo = temp / "repo"
            script = install_android_scripts(repo)
            (repo / ".env").write_text("DEBUG=false\n")

            for variant in ("debug", "sideload"):
                with self.subTest(variant=variant):
                    result = self.run_script(
                        script, "run-fast",
                        env={
                            "ANDROID_SDK_ROOT": str(temp / "missing-sdk"),
                            "PEPPY_ACCEPT_ANDROID_LICENSES": "1",
                            "PEPPY_ANDROID_BUILD_VARIANT": variant,
                        },
                    )

                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Android SDK was not found", result.stderr)
                    self.assertNotIn("command: parameter not set", result.stderr)

    def test_container_test_executes_all_ci_tasks(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp, include_test_apk=True)
            result = self.run_script(fixture["script"], "test", env=fixture["env"])

            self.assertEqual(result.returncode, 0, result.stderr)
            gradle_calls = fixture["gradle_log"].read_text()
            for task in ("jvm-smoke:run", "testDebugUnitTest", "lintDebug", "assembleDebug", "assembleDebugAndroidTest"):
                self.assertIn(task, gradle_calls)
            self.assertEqual(fixture["verify_log"].read_text(), "verify\n")
            self.assertTrue((fixture["artifacts"] / "app-debug.apk").exists())
            self.assertTrue((fixture["artifacts"] / "app-debug-androidTest.apk").exists())

    def test_build_propagates_gradle_failure_without_artifact_copy(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp, gradle_exit_code=37)
            result = self.run_script(fixture["script"], "build", env=fixture["env"])

            self.assertEqual(result.returncode, 37)
            self.assertEqual(fixture["verify_log"].read_text(), "verify\n")
            self.assertFalse((fixture["artifacts"] / "app-debug.apk").exists())

    def test_test_propagates_gradle_failure_without_artifact_copy(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp, gradle_exit_code=37)
            result = self.run_script(fixture["script"], "test", env=fixture["env"])

            self.assertEqual(result.returncode, 37)
            self.assertEqual(fixture["verify_log"].read_text(), "verify\n")
            self.assertFalse((fixture["artifacts"] / "app-debug.apk").exists())
            self.assertFalse((fixture["artifacts"] / "app-debug-androidTest.apk").exists())

    def test_host_test_dispatches_to_docker(self):
        with tempfile.TemporaryDirectory() as temp:
            fixture = self.create_android_fixture(temp)
            repo = fixture["script"].parents[2]
            (repo / ".env").touch()
            docker_log = pathlib.Path(temp) / "docker.log"
            docker = pathlib.Path(temp) / "bin/docker"
            write_stub(docker, "echo \"$@\" >> \"$DOCKER_LOG\"\nexit 0\n")
            env = fixture["env"] | {
                "DOCKER_LOG": str(docker_log),
                "PEPPY_ANDROID_CONTAINER": "0",
                "RUNNING_IN_CONTAINER": "0",
            }

            result = self.run_script(fixture["script"], "test", env=env)

            self.assertEqual(result.returncode, 0, result.stderr)
            docker_calls = docker_log.read_text()
            self.assertIn("compose version", docker_calls)
            self.assertIn("run --build --rm -v", docker_calls)
            self.assertIn("android run test", docker_calls)

    def test_smoke_requires_explicit_test_command_for_missing_apks(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = pathlib.Path(temp)
            sdk = temp / "sdk"
            (sdk / "platform-tools").mkdir(parents=True)
            adb = sdk / "platform-tools" / "adb"
            adb.write_text("#!/bin/sh\ncase \"$*\" in *devices*) echo 'emulator-5554 device' ;; *getprop*) echo x86_64 ;; esac\n")
            adb.chmod(0o755)
            artifacts = temp / "artifacts"
            artifacts.mkdir()
            (artifacts / "app-debug.apk").touch()
            result = self.run_helper("smoke", env={"ANDROID_SDK_ROOT": str(sdk), "PEPPY_ANDROID_ARTIFACTS": str(artifacts)})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("bash infra/dev/android.sh test", result.stderr)
