/**
 * Crossing, Labby's mark: a white line, a blue line, and the pink dot between
 * them. The colors are the brand's own and stay the same in every theme. Up to
 * 24px it is a heavier drawing, so that the gaps stay open.
 */
export function LabbyIcon({ size = 32, className }: { size?: number; className?: string }) {
  const small = size <= 24

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      role="img"
      aria-label="Labby"
      className={className}
    >
      <title>Labby</title>
      <rect width="64" height="64" rx="14" fill="#0f2a3d" />
      <g strokeWidth={small ? 12 : 10} strokeLinecap="round" strokeLinejoin="round">
        <path d={small ? 'M14 26v12a12 12 0 0 0 12 12h12' : 'M14 25v14a11 11 0 0 0 11 11h14'} stroke="#eaf6fc" />
        <path d={small ? 'M26 14h12a12 12 0 0 1 12 12v12' : 'M25 14h14a11 11 0 0 1 11 11v14'} stroke="#29b6f6" />
      </g>
      <circle cx="32" cy="32" r={small ? 8 : 7.5} fill="#f9a8c4" />
    </svg>
  )
}
