import Link from 'next/link'
import { ArrowUpRight, Server } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { SettingsCard, SettingsRow } from '@/components/settings/SettingsChrome'
import { SettingsPageHead } from '@/components/orbit/pages/settings/settings-nav'

export default function McpServerSettingsPage(): React.ReactElement {
  return <><SettingsPageHead /><SettingsCard title="MCP servers" description="Connect the tools that your agents and apps will use. You set the address, the keys and who may use it when you add a server.">
    <SettingsRow layout="stacked" label="Add or change a server" description="Have a server’s command or address already? Add it there, give it the keys it needs, choose who may use it and test it. The servers you have are there too.">
      <Button asChild data-visible-label variant="outline" className="h-9 w-fit gap-2"><Link href="/gateways/"><Server aria-hidden="true" className="size-4" />Manage MCP servers<ArrowUpRight aria-hidden="true" className="size-4" /></Link></Button>
    </SettingsRow>
    <SettingsRow label="Check that a tool works" description="To be sure that a server works, run one of its tools. Then do the same from each of your apps." />
  </SettingsCard></>
}
