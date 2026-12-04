package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/amirhosseintowfighi/geekvpn-android/cfscan"
	corenet "github.com/xtls/xray-core/common/net"
	core "github.com/xtls/xray-core/core"
	corestats "github.com/xtls/xray-core/features/stats"
	"github.com/xtls/xray-core/infra/conf/serial"

	// Registers every protocol, transport and app Xray ships, as the
	// official binary does.
	_ "github.com/xtls/xray-core/main/distro/all"
)

// The same default as libv2ray, so delays read the same on both clients.
const defaultDelayURL = "https://www.gstatic.com/generate_204"

type engine struct {
	out *out

	mu      sync.Mutex
	running *core.Instance

	scanner *cfscan.Scanner
	tests   *testGate
}

func newEngine(o *out) *engine {
	return &engine{out: o, scanner: cfscan.NewScanner(), tests: newTestGate()}
}

func (e *engine) handle(method string, params json.RawMessage) (any, error) {
	switch method {
	case "version":
		return map[string]string{"geekcore": version, "xray": core.Version(), "cfscan": cfscan.Version()}, nil
	case "core.start":
		p, err := decode[struct {
			Config json.RawMessage `json:"config"`
		}](params)
		if err != nil {
			return nil, err
		}
		return nil, e.start(p.Config)
	case "core.stop":
		e.stop()
		return nil, nil
	case "core.delay":
		p, err := decode[struct {
			URL       string `json:"url"`
			TimeoutMs int64  `json:"timeoutMs"`
		}](params)
		if err != nil {
			return nil, err
		}
		inst := e.instance()
		if inst == nil {
			return nil, errors.New("core is not running")
		}
		ctx, cancel := context.WithTimeout(context.Background(), timeoutOf(p.TimeoutMs, 12*time.Second))
		defer cancel()
		ms, err := measure(ctx, inst, p.URL)
		if err != nil {
			return nil, err
		}
		return map[string]int64{"ms": ms}, nil
	case "core.traffic":
		return e.traffic(), nil
	case "test.delay":
		p, err := decode[delayTest](params)
		if err != nil {
			return nil, err
		}
		return e.testDelays(p), nil
	case "test.race":
		p, err := decode[delayTest](params)
		if err != nil {
			return nil, err
		}
		return e.race(p), nil
	case "test.cancel":
		e.tests.cancelAll()
		return nil, nil
	case "test.hold":
		p, err := decode[struct {
			On bool `json:"on"`
		}](params)
		if err != nil {
			return nil, err
		}
		e.tests.setHold(p.On)
		return nil, nil
	case "scan.start":
		p, err := decode[struct {
			Config json.RawMessage `json:"config"`
			Ranges string          `json:"ranges"`
		}](params)
		if err != nil {
			return nil, err
		}
		return nil, e.scanner.Start(string(p.Config), p.Ranges, scanListener{e.out})
	case "scan.stop":
		e.scanner.Stop()
		return nil, nil
	}
	return nil, fmt.Errorf("unknown method %q", method)
}

// -- the tunnel ----------------------------------------------------------------

func load(config json.RawMessage) (*core.Instance, error) {
	c, err := serial.LoadJSONConfig(strings.NewReader(string(config)))
	if err != nil {
		return nil, fmt.Errorf("config: %w", err)
	}
	inst, err := core.New(c)
	if err != nil {
		return nil, fmt.Errorf("core: %w", err)
	}
	return inst, nil
}

// start replaces whatever runs with this config. The old instance is closed
// first: both would bind the same local proxy ports.
func (e *engine) start(config json.RawMessage) error {
	e.stop()
	inst, err := load(config)
	if err != nil {
		return err
	}
	if err := inst.Start(); err != nil {
		_ = inst.Close()
		return fmt.Errorf("start: %w", err)
	}
	e.mu.Lock()
	e.running = inst
	e.mu.Unlock()
	return nil
}

func (e *engine) stop() {
	e.mu.Lock()
	inst := e.running
	e.running = nil
	e.mu.Unlock()
	if inst != nil {
		_ = inst.Close()
	}
}

func (e *engine) instance() *core.Instance {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.running
}

func (e *engine) shutdown() {
	e.tests.cancelAll()
	e.scanner.Stop()
	e.stop()
}

// traffic reads the proxy outbound's byte counters: the config asks Xray to
// keep them (policy.system.statsOutbound*). Cumulative since start; the app
// turns two readings into a speed.
func (e *engine) traffic() map[string]int64 {
	res := map[string]int64{"up": 0, "down": 0}
	inst := e.instance()
	if inst == nil {
		return res
	}
	m, ok := inst.GetFeature(corestats.ManagerType()).(corestats.Manager)
	if !ok || m == nil {
		return res
	}
	for key, name := range map[string]string{"up": "uplink", "down": "downlink"} {
		if c := m.GetCounter("outbound>>>proxy>>>traffic>>>" + name); c != nil {
			res[key] = c.Value()
		}
	}
	return res
}

// -- delay tests -----------------------------------------------------------------

type delayTest struct {
	Items []struct {
		ID     string          `json:"id"`
		Config json.RawMessage `json:"config"`
	} `json:"items"`
	URL         string `json:"url"`
	Concurrency int    `json:"concurrency"`
	// Per server, start to answer. A server that has not answered by then is
	// blocked or too slow to use; waiting longer only holds the list up.
	TimeoutMs int64 `json:"timeoutMs"`
}

type delayResult struct {
	ID    string `json:"id"`
	Ms    int64  `json:"ms"`
	Error string `json:"error,omitempty"`
}

// Defaults: wide enough that a list of servers is tested in one or two
// rounds, short enough that dead servers do not set the pace.
const (
	defaultConcurrency = 32
	maxConcurrency     = 128
	defaultTestTimeout = 6 * time.Second
)

func timeoutOf(ms int64, def time.Duration) time.Duration {
	if ms <= 0 {
		return def
	}
	return time.Duration(ms) * time.Millisecond
}

// testGate lets the app stop every running test (test.cancel) and pause new
// probes while it connects (test.hold), so a connect never queues behind a
// list test for the same network.
type testGate struct {
	mu      sync.Mutex
	runs    map[int]context.CancelFunc
	next    int
	held    bool
	release chan struct{}
}

func newTestGate() *testGate {
	return &testGate{runs: map[int]context.CancelFunc{}, release: closedChan()}
}

func closedChan() chan struct{} {
	c := make(chan struct{})
	close(c)
	return c
}

func (g *testGate) begin() (context.Context, func()) {
	ctx, cancel := context.WithCancel(context.Background())
	g.mu.Lock()
	id := g.next
	g.next++
	g.runs[id] = cancel
	g.mu.Unlock()
	return ctx, func() {
		g.mu.Lock()
		delete(g.runs, id)
		g.mu.Unlock()
		cancel()
	}
}

func (g *testGate) cancelAll() {
	g.mu.Lock()
	defer g.mu.Unlock()
	for _, c := range g.runs {
		c()
	}
}

func (g *testGate) setHold(on bool) {
	g.mu.Lock()
	defer g.mu.Unlock()
	if on == g.held {
		return
	}
	g.held = on
	if on {
		g.release = make(chan struct{})
	} else {
		close(g.release)
	}
}

// wait blocks while a connect holds the tests back.
func (g *testGate) wait(ctx context.Context) error {
	g.mu.Lock()
	ch := g.release
	g.mu.Unlock()
	select {
	case <-ch:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// testDelays is the real-delay test: each config gets its own in-process
// Xray instance with no inbounds (no process, no port), and an HTTP request
// dialled through it. Everything runs at once up to the concurrency limit;
// results stream as test.result events as they land, and come back together.
func (e *engine) testDelays(t delayTest) []delayResult {
	ctx, done := e.tests.begin()
	defer done()
	return e.runTests(ctx, t, nil)
}

// race tests the items at once and returns the first that answers; the rest
// are stopped. A connect uses it to pick among a few servers without paying
// for each failure in turn. No answer at all: ms is -1 and error the last
// failure.
func (e *engine) race(t delayTest) delayResult {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	var once sync.Once
	winner := delayResult{Ms: -1}
	var last string
	var mu sync.Mutex
	e.runTests(ctx, t, func(r delayResult) {
		mu.Lock()
		defer mu.Unlock()
		if r.Ms >= 0 {
			once.Do(func() {
				winner = r
				cancel()
			})
		} else if r.Error != "" && !errors.Is(ctx.Err(), context.Canceled) {
			last = r.Error
		}
	})
	if winner.Ms < 0 {
		winner.Error = last
		if winner.Error == "" {
			winner.Error = "no answer"
		}
	}
	return winner
}

func (e *engine) runTests(ctx context.Context, t delayTest, onResult func(delayResult)) []delayResult {
	n := t.Concurrency
	if n <= 0 {
		n = defaultConcurrency
	}
	if n > maxConcurrency {
		n = maxConcurrency
	}
	if n > len(t.Items) {
		n = len(t.Items)
	}
	timeout := timeoutOf(t.TimeoutMs, defaultTestTimeout)
	results := make([]delayResult, len(t.Items))
	sem := make(chan struct{}, max(n, 1))
	var wg sync.WaitGroup
	for i, item := range t.Items {
		results[i] = delayResult{ID: item.ID, Ms: -1, Error: "cancelled"}
		if ctx.Err() != nil {
			continue
		}
		select {
		case sem <- struct{}{}:
		case <-ctx.Done():
			continue
		}
		wg.Add(1)
		go func(i int, id string, config json.RawMessage) {
			defer wg.Done()
			defer func() { <-sem }()
			r := delayResult{ID: id, Ms: -1}
			// Only list tests yield to a connect; a race is the connect.
			if err := e.waitUnlessRace(ctx, onResult != nil); err != nil {
				r.Error = "cancelled"
			} else if ms, err := delayOf(ctx, config, t.URL, timeout); err != nil {
				r.Error = classify(ctx, err)
			} else {
				r.Ms = ms
			}
			results[i] = r
			if onResult != nil {
				onResult(r)
			}
			// A race is the connect's own business: only list tests
			// report each server as it lands.
			if onResult == nil && r.Error != "cancelled" {
				e.out.emit("test.result", r)
			}
		}(i, item.ID, item.Config)
	}
	wg.Wait()
	return results
}

func (e *engine) waitUnlessRace(ctx context.Context, race bool) error {
	if race {
		return ctx.Err()
	}
	return e.tests.wait(ctx)
}

// classify turns a failed probe into a short, stable reason.
func classify(ctx context.Context, err error) string {
	if ctx.Err() != nil {
		return "cancelled"
	}
	if errors.Is(err, context.DeadlineExceeded) {
		return "timeout"
	}
	msg := strings.ToLower(err.Error())
	switch {
	case strings.Contains(msg, "timeout"), strings.Contains(msg, "deadline"):
		return "timeout"
	case strings.Contains(msg, "config:"), strings.Contains(msg, "core:"):
		return err.Error()
	case strings.Contains(msg, "reset"), strings.Contains(msg, "eof"), strings.Contains(msg, "closed"):
		return "closed: " + err.Error()
	}
	return err.Error()
}

func delayOf(parent context.Context, config json.RawMessage, url string, timeout time.Duration) (int64, error) {
	ctx, cancel := context.WithTimeout(parent, timeout)
	defer cancel()
	inst, err := load(config)
	if err != nil {
		return -1, err
	}
	if err := inst.Start(); err != nil {
		_ = inst.Close()
		return -1, err
	}
	defer inst.Close()
	return measure(ctx, inst, url)
}

// measure: two GETs through the instance, the faster one counts - the first
// pays for the handshake. Same method as libv2ray's measureInstDelay.
func measure(ctx context.Context, inst *core.Instance, url string) (int64, error) {
	if url == "" {
		url = defaultDelayURL
	}
	tr := &http.Transport{
		TLSHandshakeTimeout: 6 * time.Second,
		DisableCompression:  true,
		DialContext: func(ctx context.Context, network, addr string) (net.Conn, error) {
			dest, err := corenet.ParseDestination(network + ":" + addr)
			if err != nil {
				return nil, err
			}
			return core.Dial(ctx, inst, dest)
		},
	}
	defer tr.CloseIdleConnections()
	client := &http.Client{Transport: tr}

	best := int64(-1)
	var lastErr error
	for i := 0; i < 2; i++ {
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
		if err != nil {
			return -1, err
		}
		start := time.Now()
		resp, err := client.Do(req)
		if err != nil {
			lastErr = err
			continue
		}
		_, _ = io.Copy(io.Discard, resp.Body)
		resp.Body.Close()
		if resp.StatusCode != http.StatusOK && resp.StatusCode != http.StatusNoContent {
			lastErr = fmt.Errorf("status %s", resp.Status)
			continue
		}
		if ms := time.Since(start).Milliseconds(); best < 0 || ms < best {
			best = ms
		}
	}
	if best < 0 {
		if lastErr == nil {
			lastErr = errors.New("no answer")
		}
		return -1, lastErr
	}
	return best, nil
}

// -- the scanner -------------------------------------------------------------------

type scanListener struct{ out *out }

func (l scanListener) OnResult(resultJSON string) {
	l.out.emit("scan.result", json.RawMessage(resultJSON))
}

func (l scanListener) OnProgress(tested, total, found int64) {
	l.out.emit("scan.progress", map[string]int64{"tested": tested, "total": total, "found": found})
}

func (l scanListener) OnFinish(errorMessage string) {
	l.out.emit("scan.finish", map[string]string{"error": errorMessage})
}
