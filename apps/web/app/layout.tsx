import type { Metadata, Viewport } from 'next'
import { Geist_Mono, IBM_Plex_Sans, Manrope } from 'next/font/google'
import { ThemeProvider } from '@/components/theme-provider'
import './globals.css'
import './orbit/gateway.css'
import './orbit/catalog.css'
import './orbit/workspace.css'
import './orbit/observe.css'
import './orbit/home-settings.css'
import './orbit/logs-drawer.css'
import './orbit/phoenix.css'
import './orbit/palette.css'

// No weight above 600: a heading asks for more in places, and gets the 600 one.
const plex = IBM_Plex_Sans({
  subsets: ['latin'],
  weight: ['400', '500', '600'],
  variable: '--font-plex',
})

const geistMono = Geist_Mono({
  subsets: ['latin'],
  variable: '--font-geist-mono',
})

// The wordmark only.

const manrope = Manrope({
  subsets: ['latin'],
  variable: '--font-manrope',
})

export const metadata: Metadata = {
  description: 'Admin console for managing MCP server connections',
  referrer: 'no-referrer',
  icons: {
    icon: [
      {
        url: '/icon-32x32.png',
        sizes: '32x32',
        type: 'image/png',
      },
      {
        url: '/icon.svg',
        type: 'image/svg+xml',
      },
    ],
    apple: '/apple-icon.png',
  },
}

export const viewport: Viewport = {
  themeColor: [
    { media: '(prefers-color-scheme: light)', color: 'white' },
    { media: '(prefers-color-scheme: dark)', color: 'black' },
  ],
}

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode
}>) {
  return (
    // next/font's `variable` classNames must sit on <html>, not <body>:
    // globals.css declares --font-display/--font-sans on :root, and custom
    // property substitution resolves at the declaring element. With the fonts
    // scoped to <body>, `var(--font-manrope)` was invalid-at-computed-value-time
    // at :root, so the whole --font-display declaration was dropped and every
    // display title silently fell back to Inter.
    <html
      lang="en"
      suppressHydrationWarning
      className={`${plex.variable} ${geistMono.variable} ${manrope.variable}`}
    >
      <body className="font-sans antialiased overflow-x-clip">
        <ThemeProvider
          attribute="class"
          defaultTheme="dark"
          enableSystem
          disableTransitionOnChange
        >
          {children}
        </ThemeProvider>
      </body>
    </html>
  )
}
