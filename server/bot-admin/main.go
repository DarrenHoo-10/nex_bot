// Standalone operator UI. User Center is the only session and role authority.
package main

import (
	"context"
	"embed"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"time"
)

//go:embed public/*
var ui embed.FS

const identity = "https://user.nexorai.com.cn"
const origin = "https://bot-admin.nexorai.com.cn"
const login = identity + "/login?return="
const logout = identity + "/logout?return="
const reportFile = "/var/lib/nexbot-admin/report.json"

type service struct {
	memory     *http.Client
	client     *http.Client
	sessionURL string
	report     string
}

func (s *service) authorize(r *http.Request) int {
	cookies := r.CookiesNamed("user_session")
	if len(cookies) != 1 || cookies[0].Value == "" || len(cookies[0].Value) > 4096 {
		return http.StatusUnauthorized
	}
	ctx, cancel := context.WithTimeout(r.Context(), 4*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, "GET", s.sessionURL, nil)
	if err != nil {
		return http.StatusServiceUnavailable
	}
	req.Host = "user.nexorai.com.cn"
	req.AddCookie(&http.Cookie{Name: "user_session", Value: cookies[0].Value})
	req.Header.Set("Accept", "application/json")
	res, err := s.client.Do(req)
	if err != nil {
		return http.StatusServiceUnavailable
	}
	defer res.Body.Close()
	if res.StatusCode == 401 || res.StatusCode == 403 {
		return res.StatusCode
	}
	if res.StatusCode != 200 {
		return http.StatusServiceUnavailable
	}
	var result struct {
		User struct {
			UserID string `json:"userId"`
			Role   string `json:"role"`
		} `json:"user"`
	}
	body, err := io.ReadAll(io.LimitReader(res.Body, 65537))
	if err != nil || len(body) > 65536 || json.Unmarshal(body, &result) != nil || result.User.UserID == "" {
		return http.StatusServiceUnavailable
	}
	if result.User.Role != "admin" {
		return http.StatusForbidden
	}
	return http.StatusOK
}

func (s *service) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	h := w.Header()
	h.Set("Cache-Control", "private, no-store, max-age=0")
	h.Set("Vary", "Cookie")
	h.Set("X-Content-Type-Options", "nosniff")
	h.Set("Referrer-Policy", "no-referrer")
	h.Set("Cross-Origin-Resource-Policy", "same-origin")
	h.Set("X-Frame-Options", "DENY")
	h.Set("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")
	if r.Host != "bot-admin.nexorai.com.cn" {
		http.Error(w, "Invalid host", 400)
		return
	}
	var allowed string
	switch r.URL.Path {
	case memoryConfig:
		if r.Method != http.MethodPut {
			allowed = "PUT"
		}
	case memoryOverview:
		if r.Method != http.MethodGet {
			allowed = "GET"
		}
	default:
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			allowed = "GET, HEAD"
		}
	}
	if allowed != "" {
		h.Set("Allow", allowed)
		http.Error(w, "Method not allowed", http.StatusMethodNotAllowed)
		return
	}
	home := r.URL.Path == "/"
	if !home && (r.Header.Get("Origin") != "" && r.Header.Get("Origin") != origin ||
		r.Header.Get("Sec-Fetch-Site") != "" && r.Header.Get("Sec-Fetch-Site") != "same-origin" && r.Header.Get("Sec-Fetch-Site") != "none") {
		http.Error(w, "Forbidden", 403)
		return
	}
	status := s.authorize(r)
	if status != 200 {
		if home && status == 401 {
			http.Redirect(w, r, login+url.QueryEscape(origin+"/"), http.StatusSeeOther)
			return
		}
		if home && status == 403 {
			h.Set("Content-Type", "text/html; charset=utf-8")
			w.WriteHeader(status)
			io.WriteString(w, `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>无访问权限</title><h1>仅管理员可访问</h1><a href="`+logout+url.QueryEscape(origin+"/")+`">切换账号</a></html>`)
			return
		}
		http.Error(w, http.StatusText(status), status)
		return
	}
	switch r.URL.Path {
	case memoryOverview, memoryConfig:
		s.memoryAPI(w, r)
	case "/api/activity":
		f, err := os.Open(s.report)
		if err != nil {
			http.Error(w, "Report unavailable", 503)
			return
		}
		defer f.Close()
		b, err := io.ReadAll(io.LimitReader(f, 8<<20+1))
		var info struct {
			Version int   `json:"version"`
			AsOf    int64 `json:"asOf"`
		}
		if err != nil || len(b) > 8<<20 || json.Unmarshal(b, &info) != nil || info.Version != 1 || info.AsOf <= 0 ||
			time.Since(time.UnixMilli(info.AsOf)) > time.Hour || time.Until(time.UnixMilli(info.AsOf)) > time.Minute {
			http.Error(w, "Report unavailable", 503)
			return
		}
		h.Set("Content-Type", "application/json; charset=utf-8")
		w.Write(b)
	case "/", "/admin.css", "/activity.js", "/app.js", "/api.js", "/memory.js":
		path, media := "public/index.html", "text/html"
		if r.URL.Path == "/admin.css" {
			path = "public/admin.css"
			media = "text/css"
		}
		if r.URL.Path == "/activity.js" || r.URL.Path == "/app.js" || r.URL.Path == "/api.js" || r.URL.Path == "/memory.js" {
			path = "public" + r.URL.Path
			media = "text/javascript"
		}
		b, err := ui.ReadFile(path)
		if err != nil {
			http.NotFound(w, r)
			return
		}
		h.Set("Content-Type", media+"; charset=utf-8")
		w.Write(b)
	default:
		http.NotFound(w, r)
	}
}

func main() {
	app := &service{
		memory:     memoryClient(memorySocket),
		client:     &http.Client{Transport: &http.Transport{Proxy: nil, MaxIdleConnsPerHost: 8}, Timeout: 5 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }},
		sessionURL: "http://127.0.0.1:8182/v1/session", report: reportFile,
	}
	server := http.Server{Addr: "127.0.0.1:26127", Handler: app, ReadHeaderTimeout: 5 * time.Second, WriteTimeout: 15 * time.Second, IdleTimeout: 30 * time.Second, MaxHeaderBytes: 16384}
	if err := server.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatal(err)
	}
}
