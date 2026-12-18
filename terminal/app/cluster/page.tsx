import { currentControl } from "@/lib/db";
import {
  ClusterEvent,
  ControlView,
  CoreHealthReport,
  coreGetClusterEvents,
  coreGetHealth,
} from "@/lib/core";
import { ClusterView } from "@/components/ClusterView";

export const dynamic = "force-dynamic";

function asClusterEvents(body: unknown): ClusterEvent[] {
  return Array.isArray(body) ? (body as ClusterEvent[]) : [];
}

function asHealth(body: unknown): CoreHealthReport | null {
  if (!body || typeof body !== "object") return null;
  return body as CoreHealthReport;
}

export default async function ClusterPage() {
  const [control, eventsResult, healthResult] = await Promise.all([
    currentControl(),
    coreGetClusterEvents({ limit: 100 }),
    coreGetHealth(),
  ]);

  const controlView: ControlView = {
    mode: control.mode,
    killed: control.killed,
    copy_allow_v4: control.copy_allow_v4,
    copy_allow_v2: control.copy_allow_v2,
    float_rebalance_enabled: control.float_rebalance_enabled,
    copy_solo_enabled: control.copy_solo_enabled,
    copy_cluster_enabled: control.copy_cluster_enabled,
    copy_fast_path: control.copy_fast_path,
  };

  return (
    <main className="container">
      <header className="site-header">
        <div className="site-title">
          <span className="dot green" />
          Robinhood Chain Radar
        </div>
        <div className="site-subtitle">
          Cluster · convergence signals, skips, and mode toggles
        </div>
      </header>

      <ClusterView
        events={asClusterEvents(eventsResult.body)}
        control={controlView}
        health={asHealth(healthResult.body)}
      />
    </main>
  );
}
