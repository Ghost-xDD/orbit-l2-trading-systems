-- Cluster TP: second signal wallet for cluster-opened positions.
-- Populated only when exit_policy = 'cluster_hold'; NULL everywhere else.
-- The sell-observation path uses this to dispatch LeaderSell to cluster bags
-- when the peer wallet (not the entry_leader) sells.
ALTER TABLE positions ADD COLUMN cluster_peer_wallet TEXT;
CREATE INDEX idx_positions_cluster_peer_wallet
    ON positions(cluster_peer_wallet)
    WHERE cluster_peer_wallet IS NOT NULL;
