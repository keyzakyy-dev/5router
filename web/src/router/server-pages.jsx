// `dashboard/page.js`, `dashboard/endpoint/page.js` and `dashboard/cli-tools/{page,[toolId]/page}.js`
// are async server components (`await getMachineId()`). React's client renderer cannot render an
// async component, and their `@/shared/utils/machine` import pulls `node-machine-id` +
// `@/lib/dataDir` into the browser graph. Each page only does `getMachineId()` → render one
// client component, so the SPA reads the same hash the Rust server injects at boot
// (`window.__5R_BOOT__.machineId`, see web/BOOT_DATA_DESIGN.md) — synchronously, so the
// first render already carries the real value.
import { notFound, useParams } from "@/router/router.js";
import EndpointPageClient from "@/app/(dashboard)/dashboard/endpoint/EndpointPageClient";
import CLIToolsPageClient from "@/app/(dashboard)/dashboard/cli-tools/CLIToolsPageClient";
import ToolDetailClient from "@/app/(dashboard)/dashboard/cli-tools/[toolId]/ToolDetailClient";
import { CLI_TOOLS } from "@/shared/constants/cliTools";
import { getMachineIdSync } from "@/shared/utils/machineId";

export function DashboardPage() {
  return <EndpointPageClient machineId={getMachineIdSync()} />;
}

export function EndpointPage() {
  return <EndpointPageClient machineId={getMachineIdSync()} />;
}

export function CLIToolsPage() {
  return <CLIToolsPageClient machineId={getMachineIdSync()} />;
}

// `cli-tools/[toolId]/page.js` guards before it fetches anything: an id missing from
// CLI_TOOLS must reach Next's 404 inside the dashboard layout, not ToolDetailClient's own
// "Tool not found" text. NotFoundBoundary sits inside DashboardLayout, so throwing the
// sentinel here reproduces that (aside stays, 404 title first).
export function ToolDetailPage() {
  const { toolId } = useParams();
  if (!CLI_TOOLS[toolId]) notFound();
  return <ToolDetailClient toolId={toolId} machineId={getMachineIdSync()} />;
}
