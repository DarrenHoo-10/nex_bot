package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// Run only with an isolated fake user center and an ephemeral numeric fixture.
func TestAdministratorBoundary(t *testing.T) {
	var state atomic.Int32
	identityServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "GET" || r.URL.Path != "/v1/session" || r.Header.Get("Cookie") != "user_session=fixture" || r.Header.Get("Authorization") != "" {
			t.Error("Unexpected identity request")
			w.WriteHeader(400)
			return
		}
		switch state.Load() {
		case 1:
			fmt.Fprint(w, `{"user":{"userId":"local","role":"admin"}}`)
		case 2:
			fmt.Fprint(w, `{"user":{"userId":"local","role":"user","isInternal":true}}`)
		case 3:
			w.WriteHeader(500)
		case 4:
			fmt.Fprint(w, `{"user":{"role":"admin"}}`)
		default:
			w.WriteHeader(401)
		}
	}))
	defer identityServer.Close()
	path := filepath.Join(t.TempDir(), "fixture.json")
	if err := os.WriteFile(path, []byte(fmt.Sprintf(`{"version":1,"asOf":%d,"users":[{"name":"private-fixture"}]}`, time.Now().UnixMilli())), 0600); err != nil {
		t.Fatal(err)
	}
	s := &service{client: identityServer.Client(), sessionURL: identityServer.URL + "/v1/session", report: path}
	check := func(route, cookie string, role int32, status int) {
		t.Helper()
		state.Store(role)
		req := httptest.NewRequest("GET", origin+route, nil)
		req.Header.Set("Cookie", cookie)
		req.Header.Set("X-Admin", "true")
		req.Header.Set("Authorization", "Bearer never-used")
		w := httptest.NewRecorder()
		s.ServeHTTP(w, req)
		if w.Code != status || !strings.Contains(w.Header().Get("Cache-Control"), "no-store") {
			t.Fatalf("%s, state %d: %d", route, role, w.Code)
		}
		if status == 303 && !strings.HasPrefix(w.Header().Get("Location"), login) {
			t.Fatal("bad return origin")
		}
		if (route == "/api/activity" && status == 200) != strings.Contains(w.Body.String(), "private-fixture") {
			t.Fatal("wrong report access")
		}
	}
	const cookie = "other=unrelated; user_session=fixture"
	check("/", "", 0, 303)
	check("/api/activity", "", 1, 401)
	check("/api/activity", cookie+"; user_session=other", 1, 401)
	for _, path := range []string{"/", "/admin.css", "/app.js", "/api.js", "/activity.js", "/memory.js", "/api/activity"} {
		check(path, cookie, 2, 403)
		check(path, cookie, 1, 200)
		check(path, cookie, 2, 403)
		check(path, cookie, 3, 503)
		check(path, cookie, 4, 503)
	}
	check("/api/activity", cookie, 0, 401)
	check("/not-found", cookie, 1, 404)
	if err := os.WriteFile(path, []byte(`{"version":1,"asOf":1}`), 0600); err != nil {
		t.Fatal(err)
	}
	check("/api/activity", cookie, 1, 503)
}
