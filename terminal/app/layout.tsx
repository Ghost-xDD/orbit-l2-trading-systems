import "./globals.css";
import { NavTabs } from "@/components/NavTabs";

export const metadata = {
  title: "Robinhood Chain Radar",
  description: "Live memecoin discovery terminal",
};

export const viewport = {
  width: "device-width",
  initialScale: 1,
};

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>
        <NavTabs />
        {children}
      </body>
    </html>
  );
}
