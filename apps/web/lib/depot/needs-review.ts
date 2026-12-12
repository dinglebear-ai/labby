/** Artifacts whose license review is open or disputed need an operator decision. */
export function artifactNeedsReview(artifact: { license?: { reviewState?: string | null } | null }): boolean {
  const review = artifact.license?.reviewState
  return review === 'unreviewed' || review === 'disputed'
}
