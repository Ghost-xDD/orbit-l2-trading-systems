"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";

const TABS = [
  { href: "/", label: "Scanner" },
  { href: "/executor", label: "Executor" },
  { href: "/leaders", label: "Leaders" },
  { href: "/latency", label: "Latency" },
  { href: "/cluster", label: "Cluster" },
];

export function NavTabs() {
  const pathname = usePathname();
  return (
    <nav className="nav-tabs">
      <div className="nav-tabs-inner">
        {TABS.map(({ href, label }) => {
          const active = href === "/" ? pathname === "/" : pathname.startsWith(href);
          return (
            <Link key={href} href={href} className={`nav-tab${active ? " active" : ""}`}>
              {label}
            </Link>
          );
        })}
      </div>
    </nav>
  );
}
