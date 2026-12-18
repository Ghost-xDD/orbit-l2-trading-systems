import { tokenDetail } from "@/lib/db";
import { TokenDetailView } from "@/components/TokenDetail";
import { notFound } from "next/navigation";

export const dynamic = "force-dynamic";

export default async function TokenPage({
  params,
}: {
  params: Promise<{ address: string }>;
}) {
  const { address } = await params;
  const d = await tokenDetail(address);
  if (!d) notFound();
  return (
    <main className="container">
      <TokenDetailView d={d} />
    </main>
  );
}
