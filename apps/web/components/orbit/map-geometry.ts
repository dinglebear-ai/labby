/**
 * Shared Orbit map encoding (gateway and fleet modes). Pure functions only, so
 * every rule is unit-tested and no NaN can reach an SVG attribute.
 */

export type Point = { x: number; y: number }

/** Latency (ms) mapped to orbit radius: 150 at 30 ms, 360 at 2 s, logarithmic between. */
export const ORBIT_MIN_MS = 30
export const ORBIT_MAX_MS = 2000
export const ORBIT_INNER = 150
export const ORBIT_SPAN = 210
export const ORBIT_OFFLINE = 372
export const UNKNOWN_LATENCY_MS = 300
export const DONUT_RADIUS = 58

const clamp01 = (value: number) => (Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0)

/** The prototype's fixed canvas: maps lay out at this size or larger and scale down to fit. */
export const MAP_CANVAS = { width: 1440, height: 900 }

/** Zoom that fits the prototype canvas into the viewport: 1 when it fits, never below 0.5. */
export function mapZoom(width: number, height: number): number {
  if (!(width > 0) || !(height > 0)) return 1
  return Math.max(0.5, Math.min(1, width / MAP_CANVAS.width, height / MAP_CANVAS.height))
}

/** Core position as fractions of the map; each map places it where its mock does. */
export function core(width: number, height: number, fx = 0.5, fy = 0.47): Point {
  return { x: safe(width) * fx, y: safe(height) * fy }
}

export function safe(value: number): number {
  return Number.isFinite(value) && value > 0 ? value : 0
}

export function orbitRadius(ms: number | undefined, connected: boolean): number {
  if (!connected) return ORBIT_OFFLINE
  const latency = typeof ms === 'number' && Number.isFinite(ms) && ms > 0 ? ms : UNKNOWN_LATENCY_MS
  const t = clamp01(Math.log10(latency / ORBIT_MIN_MS) / Math.log10(ORBIT_MAX_MS / ORBIT_MIN_MS))
  return ORBIT_INNER + ORBIT_SPAN * t
}

/** Orb radius by traffic share: 8 at zero, 20 for the busiest. */
export function orbRadius(calls: number, maxCalls: number): number {
  if (!(maxCalls > 0) || !(calls > 0)) return 8
  return 8 + 12 * Math.sqrt(Math.min(1, calls / maxCalls))
}

/** The prototype's three latency rings. */
export function latencyRings(): Array<{ ms: number; r: number; label: string }> {
  return [100, 500, 2000].map((ms) => ({ ms, r: orbitRadius(ms, true), label: formatLatency(ms) }))
}

/** `180 ms` below a second, `1.9 s` from a second up. */
export function formatLatency(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '—'
  return ms >= 1000 ? `${Number((ms / 1000).toFixed(1))} s` : `${Math.round(ms)} ms`
}

/** Edge stroke by traffic share: 0.9 idle up to 3.5 for the busiest server. */
export function edgeWidth(calls: number, maxCalls: number): number {
  if (!(maxCalls > 0) || !(calls > 0)) return 0.9
  return 0.9 + 2.6 * Math.sqrt(Math.min(1, calls / maxCalls))
}

/** Clients on an arc left of the core, 20° apart and centred on 180°. */
export function clientArc(count: number, center: Point, radius: number, drift = 0): Point[] {
  return Array.from({ length: count }, (_, index) => polar(center, radius, 180 + drift + ((count - 1) / 2 - index) * 20))
}

/** Label angle for the rings, clear of the right-hand server arc. */
export const RING_LABEL_ANGLE = -118

/** Arcs of the traffic-share donut, in radians from the top; empty without traffic. */
export function donutArcs(items: Array<{ id: string; calls: number }>): Array<{ id: string; start: number; end: number }> {
  const total = items.reduce((sum, item) => sum + (item.calls > 0 ? item.calls : 0), 0)
  if (!(total > 0)) return []
  let start = 0
  return items
    .filter((item) => item.calls > 0)
    .map((item) => {
      const end = start + (item.calls / total) * Math.PI * 2
      const arc = { id: item.id, start, end }
      start = end
      return arc
    })
}

/** Stable angles over −80°…80° for names sorted alphabetically. */
export function serverAngles(names: readonly string[]): Map<string, number> {
  const sorted = [...new Set(names)].sort((a, b) => a.localeCompare(b))
  const angles = new Map<string, number>()
  if (sorted.length === 1) angles.set(sorted[0], 0)
  else sorted.forEach((name, index) => angles.set(name, -80 + (160 * index) / (sorted.length - 1)))
  return angles
}

export function polar(center: Point, radius: number, degrees: number): Point {
  const radians = (degrees * Math.PI) / 180
  return { x: center.x + radius * Math.cos(radians), y: center.y + radius * Math.sin(radians) }
}

/** The prototype's edge: a quadratic that leaves `from` level and bends into `to`. */
export function curvePath(from: Point, to: Point): string {
  const f = (value: number) => (Number.isFinite(value) ? String(Math.round(value)) : '0')
  return `M${f(from.x)} ${f(from.y)} Q${f((from.x + to.x) / 2)} ${f(from.y)} ${f(to.x)} ${f(to.y)}`
}

/** Evenly spaced column positions, centred on `centerY`. */
export function column(count: number, x: number, centerY: number, gap: number): Point[] {
  return Array.from({ length: count }, (_, index) => ({ x, y: centerY + (index - (count - 1) / 2) * gap }))
}

/**
 * Orbit scale that keeps the offline ring (372) inside the free vertical space
 * around the core: clear of the top chrome (110px) and of `reserveBottom`.
 */
export function orbitScale(height: number, coreY: number, reserveBottom: number): number {
  const room = Math.min(coreY - 110, height - reserveBottom - coreY)
  if (!Number.isFinite(room) || room <= 0) return 0.5
  return Math.min(1, Math.max(0.5, room / ORBIT_OFFLINE))
}
