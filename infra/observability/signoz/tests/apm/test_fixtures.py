#!/usr/bin/env python3
"""Check that the runtime privacy fixtures retain both positive and hostile cases."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class FixtureTests(unittest.TestCase):
    def test_generated_batches_have_positive_and_forbidden_cases(self):
        with tempfile.TemporaryDirectory() as directory:
            subprocess.run(
                [sys.executable, str(Path(__file__).with_name("fixtures.py")), directory],
                check=True,
            )
            for service in ("hosted", "relay", "hosted-mcp"):
                for signal in ("traces", "metrics"):
                    stem = Path(directory) / f"{service}-{signal}"
                    dirty = json.loads(stem.with_suffix(".json").read_text())
                    clean = json.loads(Path(f"{stem}-clean.json").read_text())
                    self.assertIn("CANARY-apm-private", json.dumps(dirty))
                    self.assertNotIn("CANARY-apm-private", json.dumps(clean))
                    self.assertIn(service, json.dumps(clean))
                    self.assertIn("peppy-apm", json.dumps(clean))
                    if signal == "traces":
                        span = dirty["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
                        self.assertTrue(span["links"])
                        self.assertTrue(span["events"])
                        self.assertEqual(span["traceState"], "CANARY-apm-private")
                    else:
                        metric = dirty["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]
                        self.assertTrue(metric["sum"]["dataPoints"][0]["exemplars"])


if __name__ == "__main__":
    unittest.main()
