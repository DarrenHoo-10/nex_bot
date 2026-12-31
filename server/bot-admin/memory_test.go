package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

type transportFunc func(*http.Request) (*http.Response, error)

func (f transportFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

// Synthetic identity server and in-memory relay only. Never touch a real config.
func TestUnifiedMemorySite(t *testing.T) {
	var admin atomic.Bool
	identityServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		role := "user"
		if admin.Load() {
			role = "admin"
		}
		fmt.Fprintf(w, `{"user":{"userId":"test","role":%q}}`, role)
	}))
	defer identityServer.Close()
	var sent int
	remote := http.Client{Transport: transportFunc(func(req *http.Request) (*http.Response, error) {
		sent++
		if req.Header.Get("Cookie") != "" || req.Header.Get("Authorization") != "" || req.Header.Get("Origin") != "" {
			t.Fatal("unexpected browser credentials")
		}
		w := httptest.NewRecorder()
		switch req.URL.String() {
		case memoryTarget + "/overview?days=7":
			if req.Method != "GET" {
				t.Fatal("overview method")
			}
			io.WriteString(w, `{"config":{"version":1,"profileId":"main","enabled":true},
        "start":1,"end":2,"profiles":[{"id":"main","label":"model","provider":"openai","model":"m","apiKey":"never-expose"}],
        "rows":[{"workspaceId":"fixture-id","model":"m","profileId":"main","inputTokens":12},
        {"workspaceId":"unmatched-id","model":"m","profileId":"main","outputTokens":7}]}`)
		case memoryTarget + "/config":
			raw, _ := io.ReadAll(req.Body)
			if req.Method != "PUT" || req.Header.Get("Content-Type") != "application/json" || !strings.Contains(string(raw), `"profileId":"main"`) {
				t.Fatal("bad config request")
			}
			if strings.Contains(string(raw), `"version":0`) {
				w.WriteHeader(409)
			} else {
				w.WriteHeader(204)
			}
		default:
			t.Fatal("wrong upstream route")
		}
		return w.Result(), nil
	})}
	dir := t.TempDir()
	labels := fmt.Sprintf(`{"asOf":%d,"accounts":{"fixture-id":{"name":"Sample","handle":"sample"}}}`, time.Now().UnixMilli())
	if err := os.WriteFile(filepath.Join(dir, "accounts.json"), []byte(labels), 0600); err != nil {
		t.Fatal(err)
	}
	s := &service{client: identityServer.Client(), sessionURL: identityServer.URL + "/v1/session", memory: &remote, report: filepath.Join(dir, "report.json")}
	request := func(method, path, body, site string, cookie bool, want int) string {
		t.Helper()
		r := httptest.NewRequest(method, origin+path, strings.NewReader(body))
		if cookie {
			r.Header.Set("Cookie", "user_session=fixture")
		}
		if site != "" {
			r.Header.Set("Origin", site)
		}
		r.Header.Set("Content-Type", "application/json")
		r.Header.Set("X-NexBot-Admin", "memory")
		w := httptest.NewRecorder()
		s.ServeHTTP(w, r)
		if w.Code != want || !strings.Contains(w.Header().Get("Cache-Control"), "no-store") {
			t.Fatalf("%s %s: got %d, want %d", method, path, w.Code, want)
		}
		return w.Body.String()
	}
	const view = memoryOverview + "?days=7"
	const save = `{"version":1,"profileId":"main","enabled":true}`
	request("GET", view, "", origin, false, 401)
	request("PUT", memoryConfig, save, origin, false, 401)
	request("GET", view, "", origin, true, 403)
	request("PUT", memoryConfig, save, origin, true, 403)
	admin.Store(true)
	request("PUT", memoryConfig, save, "", true, 403)
	request("PUT", memoryConfig, save, "https://other.invalid", true, 403)
	request("GET", memoryConfig, "", origin, true, 405)
	request("GET", view+"&days=1", "", origin, true, 400)
	request("GET", memoryOverview+"?days=15", "", origin, true, 400)
	request("PUT", memoryConfig, `{"version":1,"enabled":true}`, origin, true, 400)
	request("PUT", memoryConfig, `{"version":1,"enabled":false,"endpoint":"https://invalid.example"}`, origin, true, 400)
	request("GET", "/memory-admin/", "", origin, true, 404)
	if sent != 0 {
		t.Fatal("unexpected relay request")
	}
	body := request("GET", view, "", origin, true, 200)
	var data memoryView
	if json.Unmarshal([]byte(body), &data) != nil || len(data.Rows) != 2 || data.Rows[0].Handle != "sample" || data.Rows[0].Input != 12 || data.Rows[1].Output != 7 || data.Unmatched != 1 {
		t.Fatal("wrong account or metering projection")
	}
	for _, term := range []string{"never-expose", "workspaceId", "fixture-id", "unmatched-id"} {
		if strings.Contains(body, term) {
			t.Fatal("non-public field")
		}
	}
	request("PUT", memoryConfig, save, origin, true, 204)
	request("PUT", memoryConfig, strings.Replace(save, `"version":1`, `"version":0`, 1), origin, true, 409)
	admin.Store(false)
	request("PUT", memoryConfig, save, origin, true, 403)
	if sent != 3 {
		t.Fatal("unexpected retry or missing authorization check")
	}
}
