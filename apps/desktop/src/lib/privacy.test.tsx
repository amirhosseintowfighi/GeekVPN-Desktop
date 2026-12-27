import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";
import { useHideIp } from "./privacy";

it("hides on every page at once and remembers it", () => {
  localStorage.clear();
  const home = renderHook(() => useHideIp());
  const leak = renderHook(() => useHideIp());
  expect(home.result.current[0]).toBe(false);
  act(() => home.result.current[1](true));
  expect(leak.result.current[0]).toBe(true);
  expect(renderHook(() => useHideIp()).result.current[0]).toBe(true);
  act(() => leak.result.current[1](false));
  expect(home.result.current[0]).toBe(false);
});
