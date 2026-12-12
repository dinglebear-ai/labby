/**
 * Decorative layers behind the Orbit console: aurora curtains, a drifting
 * three-layer starfield, two meteors,
 * film grain and a vignette. All motion is CSS, so `prefers-reduced-motion`
 * stops it; the light theme hides the whole layer.
 */
export function OrbitBackdrop() {
  return (
    <div className="orbit-backdrop" aria-hidden="true">
      <div className="orbit-curtain" />
      <div className="orbit-curtain c2" />
      <div className="orbit-stars s1" />
      <div className="orbit-stars s2" />
      <div className="orbit-stars s3" />
      <span className="orbit-meteor" style={{ left: '80%', top: '11%' }} />
      <span className="orbit-meteor m2" style={{ left: '58%', top: '5%' }} />
      <svg className="orbit-grain">
        <filter id="orbit-grain-filter">
          <feTurbulence type="fractalNoise" baseFrequency=".9" numOctaves="2" stitchTiles="stitch" />
          <feColorMatrix values="0 0 0 0 1  0 0 0 0 1  0 0 0 0 1  0 0 0 .9 0" />
        </filter>
        <rect width="100%" height="100%" filter="url(#orbit-grain-filter)" />
      </svg>
      <div className="orbit-vignette" />
    </div>
  )
}

/** The heartbeat pulse, drawn by a map at its own gateway core. */
export function CoreHeartbeat({ x, y }: { x: number; y: number }) {
  return (
    <svg className="orbit-heartbeat" viewBox="-640 -640 1280 1280" style={{ left: x, top: y }} aria-hidden="true">
      <circle r="60" className="beat" />
      <circle r="60" className="beat b2" />
    </svg>
  )
}
