/** @type {import('next').NextConfig} */
const nextConfig = {
  // Lean runtime image for Docker: bundles only the traced dependencies
  // instead of shipping full node_modules.
  output: "standalone",
};

module.exports = nextConfig;
