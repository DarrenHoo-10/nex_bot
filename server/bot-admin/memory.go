package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"mime"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"time"
)

const (
	memoryOverview = "/api/memory/overview"
	memoryConfig   = "/api/memory/config"
	memorySocket   = "/var/lib/nexbot-admin/memory.sock"
	memoryTarget   = "http://nexbot-memory.local/_private/nexbot/memory"
	maxSafe        = 9_007_199_254_740_991
)

var profilePattern = regexp.MustCompile("^[A-Za-z0-9_-]{1,64}$")

// The local relay alone owns the mTLS client credentials. No request-provided
// host, path, cookie or authorization header is passed to the private service.
func memoryClient(socket string) *http.Client {
	return &http.Client{
		Transport: &http.Transport{
			DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
				dialer := net.Dialer{Timeout: 2 * time.Second}
				return dialer.DialContext(ctx, "unix", socket)
			},
			MaxConnsPerHost: 4, IdleConnTimeout: 30 * time.Second, DisableCompression: true,
		},
		Timeout:       9 * time.Second,
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
}

type memoryChoice struct {
	Version   *int64  `json:"version"`
	Enabled   *bool   `json:"enabled"`
	ProfileID *string `json:"profileId"`
}

func (c memoryChoice) valid() bool {
	return c.Enabled != nil && c.Version != nil && *c.Version >= 0 && *c.Version <= maxSafe &&
		(c.ProfileID != nil && profilePattern.MatchString(*c.ProfileID) || c.ProfileID == nil && !*c.Enabled)
}

type modelProfile struct {
	ID       string `json:"id"`
	Label    string `json:"label"`
	Model    string `json:"model"`
	Provider string `json:"provider"`
}

type memoryUsage struct {
	WorkspaceID    string `json:"workspaceId,omitempty"`
	Name           string `json:"name"`
	Handle         string `json:"handle"`
	Account        int    `json:"account"`
	Model          string `json:"model"`
	ProfileID      string `json:"profileId"`
	ProfileVersion int64  `json:"profileVersion"`
	Calls          int64  `json:"calls"`
	Input          int64  `json:"inputTokens"`
	Output         int64  `json:"outputTokens"`
	Read           int64  `json:"cacheReadTokens"`
	Write          int64  `json:"cacheWriteTokens"`
	Unknown        int64  `json:"unknownCalls"`
	Failed         int64  `json:"failedCalls"`
	Pending        int64  `json:"pendingCalls"`
}
type memoryView struct {
	Profiles  []modelProfile `json:"profiles"`
	Config    memoryChoice   `json:"config"`
	Rows      []memoryUsage  `json:"rows"`
	Missing   int            `json:"incompleteWorkspaces"`
	Unmatched int            `json:"unmatchedAccounts"`
	Start     int64          `json:"start"`
	End       int64          `json:"end"`
}

type accountLabel struct {
	Name   string `json:"name"`
	Handle string `json:"handle"`
}

func (s *service) accountLabels() map[string]accountLabel {
	f, err := os.Open(filepath.Join(filepath.Dir(s.report), "accounts.json"))
	if err != nil {
		return nil
	}
	defer f.Close()
	var data struct {
		AsOf     int64                   `json:"asOf"`
		Accounts map[string]accountLabel `json:"accounts"`
	}
	b, err := io.ReadAll(io.LimitReader(f, 8<<20+1))
	if err != nil || len(b) > 8<<20 || json.Unmarshal(b, &data) != nil || time.Since(time.UnixMilli(data.AsOf)) > time.Hour || time.Until(time.UnixMilli(data.AsOf)) > time.Minute {
		return nil
	}
	return data.Accounts
}

// Discard internal workspace identifiers even when the account snapshot is
// absent. Ordinals are stable only within this response and its CSV.
func (v *memoryView) labelRows(labels map[string]accountLabel) bool {
	if v.Profiles == nil || v.Rows == nil || !v.Config.valid() || v.End <= v.Start || v.Start <= 0 || v.Missing < 0 {
		return false
	}
	ids := make(map[string]int)
	v.Unmatched = 0
	for i := range v.Rows {
		row := &v.Rows[i]
		id := row.WorkspaceID
		if id == "" {
			return false
		}
		label, ok := labels[id]
		if ids[id] == 0 {
			ids[id] = len(ids) + 1
			if !ok {
				v.Unmatched++
			}
		}
		row.WorkspaceID = ""
		row.Account = ids[id]
		row.Name = label.Name
		row.Handle = label.Handle
	}
	return true
}

func (s *service) memoryAPI(w http.ResponseWriter, r *http.Request) {
	var route string
	var body io.Reader
	save := r.URL.Path == memoryConfig
	if save {
		// A browser write must be an explicit, same-origin JSON request.
		if r.Header.Get("Origin") != origin || r.Header.Get("X-NexBot-Admin") != "memory" {
			http.Error(w, "Forbidden", 403)
			return
		}
		media, _, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
		if err != nil || media != "application/json" {
			http.Error(w, "JSON required", 415)
			return
		}
		var choice memoryChoice
		raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, 1024))
		if err != nil {
			http.Error(w, "Invalid request", 400)
			return
		}
		d := json.NewDecoder(bytes.NewReader(raw))
		d.DisallowUnknownFields()
		if r.URL.RawQuery != "" || d.Decode(&choice) != nil || d.Decode(new(any)) != io.EOF || !choice.valid() {
			http.Error(w, "Invalid choice", 400)
			return
		}
		payload, err := json.Marshal(choice)
		if err != nil {
			http.Error(w, "Invalid choice", 400)
			return
		}
		body = bytes.NewReader(payload)
		route = "/config"
	} else {
		q, err := url.ParseQuery(r.URL.RawQuery)
		days := q.Get("days")
		if err != nil || len(q) != 1 || len(q["days"]) != 1 || (days != "1" && days != "7" && days != "30") {
			http.Error(w, "Invalid range", 400)
			return
		}
		route = "/overview?days=" + days
	}
	if s.memory == nil {
		http.Error(w, "Memory unavailable", 503)
		return
	}
	req, err := http.NewRequestWithContext(r.Context(), r.Method, memoryTarget+route, body)
	if err != nil {
		http.Error(w, "Request failed", 500)
		return
	}
	if save {
		req.Header.Set("Content-Type", "application/json")
	}
	res, err := s.memory.Do(req)
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) {
			http.Error(w, "Timeout", 504)
			return
		}
		http.Error(w, "Memory unavailable", 503)
		return
	}
	defer res.Body.Close()
	switch res.StatusCode {
	case 400, 409, 422, 429:
		http.Error(w, http.StatusText(res.StatusCode), res.StatusCode)
		return
	case 204:
		if save {
			w.WriteHeader(204)
			return
		}
	case 200:
		if !save {
			raw, err := io.ReadAll(io.LimitReader(res.Body, 8<<20+1))
			var data memoryView
			if err == nil && len(raw) <= 8<<20 && json.Unmarshal(raw, &data) == nil && data.labelRows(s.accountLabels()) {
				w.Header().Set("Content-Type", "application/json; charset=utf-8")
				json.NewEncoder(w).Encode(data)
				return
			}
		}
	}
	http.Error(w, "Memory unavailable", 503)
}
