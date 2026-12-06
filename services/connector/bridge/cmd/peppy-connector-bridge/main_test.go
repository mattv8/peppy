package main

import (
	"strings"
	"testing"
)

func envFrom(vars map[string]string) func(string) string {
	return func(name string) string { return vars[name] }
}

// baseEnv is the minimum the bridge needs: the required state directory and peer UID.
func baseEnv() map[string]string {
	return map[string]string{
		envStateDir: "/var/lib/peppy-connector-bridge",
		envPeerUID:  "10002",
	}
}

func withEnv(extra map[string]string) map[string]string {
	vars := baseEnv()
	for k, v := range extra {
		vars[k] = v
	}
	return vars
}

func TestLoadConfigPluginDefaults(t *testing.T) {
	cfg, err := loadConfig(envFrom(baseEnv()))
	if err != nil {
		t.Fatalf("loadConfig: %v", err)
	}
	if cfg.pluginDir != "/opt/peppy-connector/plugins" {
		t.Fatalf("pluginDir = %q, want the default mount", cfg.pluginDir)
	}
	if cfg.pluginsFile != "/opt/peppy-connector/plugins/plugins.json" {
		t.Fatalf("pluginsFile = %q, want <plugin dir>/plugins.json", cfg.pluginsFile)
	}
}

func TestLoadConfigPluginsFileFollowsPluginDir(t *testing.T) {
	cfg, err := loadConfig(envFrom(withEnv(map[string]string{envPluginDir: "/srv/peppy"})))
	if err != nil {
		t.Fatalf("loadConfig: %v", err)
	}
	if cfg.pluginsFile != "/srv/peppy/plugins.json" {
		t.Fatalf("pluginsFile = %q, want /srv/peppy/plugins.json", cfg.pluginsFile)
	}
}

func TestLoadConfigPluginOverrides(t *testing.T) {
	cfg, err := loadConfig(envFrom(withEnv(map[string]string{
		envPluginDir:   "/srv/peppy",
		envPluginsFile: "/etc/peppy/plugins.json",
	})))
	if err != nil {
		t.Fatalf("loadConfig: %v", err)
	}
	if cfg.pluginDir != "/srv/peppy" || cfg.pluginsFile != "/etc/peppy/plugins.json" {
		t.Fatalf("got dir %q and file %q", cfg.pluginDir, cfg.pluginsFile)
	}
}

func TestLoadConfigRejectsRelativePluginPaths(t *testing.T) {
	cases := map[string]string{
		envPluginDir:   "plugins",
		envPluginsFile: "plugins.json",
	}
	for name, value := range cases {
		t.Run(name, func(t *testing.T) {
			_, err := loadConfig(envFrom(withEnv(map[string]string{name: value})))
			if err == nil || !strings.Contains(err.Error(), name) {
				t.Fatalf("loadConfig error = %v, want one naming %s", err, name)
			}
		})
	}
}

func TestLoadConfigKeepsExistingValidation(t *testing.T) {
	if _, err := loadConfig(envFrom(map[string]string{envStateDir: "/var/lib/x"})); err == nil {
		t.Fatal("missing peer UID accepted")
	}
	if _, err := loadConfig(envFrom(withEnv(map[string]string{envStateDir: "state"}))); err == nil {
		t.Fatal("relative state dir accepted")
	}
}
