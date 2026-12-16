import json
import re
import unittest
from pathlib import Path


DASHBOARD = Path(__file__).with_name("peppy-apm.json")
METRICS = {
    "peppy_operations_total",
    "peppy_duration_seconds_bucket",
    "peppy_connections",
    "peppy_release_info",
    "peppy_telemetry_total",
    "peppy_queue_depth",
}


class DashboardTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dashboard = json.loads(DASHBOARD.read_text())
        cls.widgets = cls.dashboard["widgets"]
        cls.queries = [
            item["query"]
            for widget in cls.widgets
            if widget.get("query", {}).get("queryType") == "promql"
            for item in widget["query"]["promql"]
            if item["query"]
        ]

    def test_layout_and_query_identity(self):
        ids = [widget["id"] for widget in self.widgets]
        self.assertEqual(len(ids), len(set(ids)))
        layouts = {item["i"] for item in self.dashboard["layout"]}
        for row in self.dashboard["panelMap"].values():
            layouts.update(item["i"] for item in row["widgets"])
        self.assertEqual(set(ids), layouts)
        for prefix in ("overview-", "db-", "delivery-", "mcp-", "release-", "telemetry-"):
            self.assertTrue(any(identifier.startswith(prefix) for identifier in ids), prefix)
        self.assertTrue(self.queries)

    def test_every_metric_selector_is_trusted_and_bounded(self):
        found = set()
        for query in self.queries:
            rendered = re.sub(r"\{\{.*?\}\}", "", query)
            selectors = re.findall(r"\b(peppy_[a-z_]+)\s*\{([^}]*)\}", rendered)
            self.assertTrue(selectors, query)
            self.assertEqual(len(re.findall(r"\bpeppy_[a-z_]+\b", query)), len(selectors), query)
            for metric, labels in selectors:
                found.add(metric)
                self.assertIn('apm_source="hosted-apm"', labels, query)
                self.assertRegex(labels, r'\bservice[=~]+')
                self.assertRegex(labels, r'\bslot[=~]+')
                self.assertRegex(labels, r'\breplica[=~]+')
                for label in re.findall(r'([a-z_]+)\s*(?:=~|!~|!=|=)', labels):
                    self.assertIn(label, {"apm_source", "service", "slot", "replica", "operation", "outcome", "reason", "le"})
            for group in re.findall(r"\bby\s*\(([^)]*)\)", query):
                for label in group.split(","):
                    self.assertIn(label.strip(), {"service", "slot", "replica", "operation", "outcome", "reason", "revision", "le"})
            self.assertNotRegex(query, r"\[(?:[0-9]+s|1m)\]")
        self.assertEqual(found, METRICS)

    def test_multiselect_variables_use_direct_expansion(self):
        for query in self.queries:
            self.assertNotIn("{{range", query)
            for label in ("slot", "replica"):
                self.assertIn("{{." + label + "}}", query)
            if 'service="hosted-mcp"' not in query:
                self.assertIn("{{.service}}", query)

    def test_histograms_and_telemetry_are_not_mixed(self):
        text = "\n".join(self.queries)
        for quantile in ("0.50", "0.95", "0.99"):
            self.assertIn(f"histogram_quantile({quantile}", text)
        for widget in self.widgets:
            if widget["id"] == "telemetry-drops":
                self.assertIn('reason!="sampled_out"', widget["query"]["promql"][0]["query"])
            if widget["id"] == "telemetry-sampled-out":
                self.assertIn('reason="sampled_out"', widget["query"]["promql"][0]["query"])

    def test_variables_are_scoped_to_trusted_series(self):
        variables = self.dashboard["variables"]
        self.assertEqual({item["name"] for item in variables.values()}, {"service", "slot", "replica"})
        for variable in variables.values():
            self.assertTrue(variable["multiSelect"])
            self.assertTrue(variable["showALLOption"])
            self.assertIn("hosted-apm", variable["queryValue"])
            self.assertIn("apm_source", variable["queryValue"])

    def test_reporting_and_operation_coverage(self):
        widgets = {widget["id"]: widget for widget in self.widgets}
        reporting = widgets["telemetry-reporting"]["query"]["promql"][0]["query"]
        self.assertIn("time() - max by (service,slot,replica) (timestamp(", reporting)
        self.assertNotIn("revision", reporting)
        latency = widgets["overview-latency"]["query"]["promql"]
        for item in latency:
            for operation in ("handler", "ws_message", "sync"):
                self.assertIn(operation, item["query"])
        provider = widgets["delivery-provider-p95"]["query"]["promql"][0]["query"]
        self.assertIn("by (le,service)", provider)
        errors = widgets["release-errors"]["query"]["promql"][0]["query"]
        self.assertIn(" / ", errors)
        self.assertIn("outcome=\"error\"", errors)
        self.assertIn("by (service,slot)", errors)
        self.assertIn("or (0 *", errors)
        self.assertEqual(widgets["release-errors"]["yAxisUnit"], "percentunit")
        self.assertEqual(widgets["telemetry-reporting"]["yAxisUnit"], "s")
        for item in widgets["overview-latency"]["query"]["promql"]:
            self.assertIn("histogram_quantile(", item["query"])
        self.assertIn("1%", widgets["overview-latency"]["description"])
        self.assertIn("subject to caps", widgets["overview-latency"]["description"])
        self.assertIn("hosted-mcp", widgets["mcp-latency"]["description"])


if __name__ == "__main__":
    unittest.main()
