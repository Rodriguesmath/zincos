import React, { useState } from 'react'

// function FakeCommentedOut(x: number) {}
/* export function AlsoCommented() { return null } */

export interface LoginProps {
  redirectTo?: string
}

const LoginPage = (props: LoginProps) => {
  const [loading, setLoading] = useState(false)

  const handleSubmit = async (e: React.FormEvent<HTMLFormElement>) => {
    e.preventDefault()
    setLoading(true)
  }

  return (
    <form onSubmit={handleSubmit}>
      <span>{props.redirectTo || 'function notASymbol() {}'}</span>
      <button disabled={loading}>Sign in</button>
    </form>
  )
}

export const HelperBadge = ({ label }: { label: string }) => <span>{label}</span>

export default LoginPage
