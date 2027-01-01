type SessionUser = {
  sub: string
  email?: string | null
}

export function sessionPrimaryEmail(user: SessionUser) {
  return user.email?.trim() || user.sub
}
