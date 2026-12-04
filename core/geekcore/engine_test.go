package main

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"
)

func newTestEngine() *engine {
	return newEngine(&out{enc: json.NewEncoder(&bytes.Buffer{})})
}

func direct() json.RawMessage {
	return json.RawMessage(`{"log":{"loglevel":"none"},"outbounds":[{"protocol":"freedom"}]}`)
}

func dead() json.RawMessage {
	return json.RawMessage(`{"log":{"loglevel":"none"},"outbounds":[{"protocol":"blackhole"}]}`)
}

func items(cfgs ...json.RawMessage) delayTest {
	var t delayTest
	for i, c := range cfgs {
		t.Items = append(t.Items, struct {
			ID     string          `json:"id"`
			Config json.RawMessage `json:"config"`
		}{ID: string(rune('a' + i)), Config: c})
	}
	return t
}

func origin(t *testing.T) *httptest.Server {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusNoContent) }))
	t.Cleanup(srv.Close)
	return srv
}

func TestDelaysAnswerAndFailFast(t *testing.T) {
	e := newTestEngine()
	tt := items(direct(), dead(), direct())
	tt.URL = origin(t).URL
	tt.TimeoutMs = 1500
	start := time.Now()
	res := e.testDelays(tt)
	if res[0].Ms < 0 || res[2].Ms < 0 {
		t.Fatalf("working configs failed: %+v", res)
	}
	if res[1].Ms >= 0 {
		t.Fatalf("blackhole answered: %+v", res[1])
	}
	if d := time.Since(start); d > 3*time.Second {
		t.Fatalf("a dead server held the run for %v", d)
	}
}

func TestRacePicksAnAnsweringServer(t *testing.T) {
	e := newTestEngine()
	tt := items(dead(), direct())
	tt.URL = origin(t).URL
	tt.TimeoutMs = 5000
	start := time.Now()
	r := e.race(tt)
	if r.ID != "b" || r.Ms < 0 {
		t.Fatalf("race: %+v", r)
	}
	if d := time.Since(start); d > 2*time.Second {
		t.Fatalf("race waited for the dead one: %v", d)
	}
}

func TestHoldAndCancel(t *testing.T) {
	e := newTestEngine()
	e.tests.setHold(true)
	tt := items(direct())
	tt.URL = origin(t).URL
	done := make(chan []delayResult)
	go func() { done <- e.testDelays(tt) }()
	select {
	case <-done:
		t.Fatal("a held test ran")
	case <-time.After(300 * time.Millisecond):
	}
	e.tests.cancelAll()
	res := <-done
	if res[0].Error != "cancelled" {
		t.Fatalf("not cancelled: %+v", res)
	}
	e.tests.setHold(false)
	if res := e.testDelays(tt); res[0].Ms < 0 {
		t.Fatalf("after release: %+v", res)
	}
}

func TestRaceIgnoresHold(t *testing.T) {
	e := newTestEngine()
	e.tests.setHold(true)
	defer e.tests.setHold(false)
	tt := items(direct())
	tt.URL = origin(t).URL
	if r := e.race(tt); r.Ms < 0 {
		t.Fatalf("race held: %+v", r)
	}
}
