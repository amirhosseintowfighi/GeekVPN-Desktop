/**
 * The outline of a speed history as SVG paths in a `w`×`h` box: the newest
 * sample at the right edge, `slots` samples across, so a short history grows
 * in from the right. The scale is the history's own peak, but never below
 * `floor`: a few idle bytes must not look like a busy line.
 */
export function sparkPath(values: number[], slots: number, w: number, h: number, floor: number): { line: string; area: string } | null {
  const v = values.slice(-slots);
  if (v.length < 2 || slots < 2) return null;
  const top = Math.max(floor, ...v);
  const x = (i: number) => +((w * (slots - v.length + i)) / (slots - 1)).toFixed(1);
  const y = (n: number) => +(h - (Math.max(0, n) / top) * h).toFixed(1);
  const line = v.map((n, i) => `${i ? "L" : "M"}${x(i)} ${y(n)}`).join("");
  return { line, area: `${line}L${w} ${h}L${x(0)} ${h}Z` };
}
