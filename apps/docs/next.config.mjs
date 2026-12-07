import { createMDX } from 'fumadocs-mdx/next';

const withMDX = createMDX();

// Static export for GitHub Pages; the Pages workflow sets DOCS_BASE_PATH=/<repo>.
const basePath = process.env.DOCS_BASE_PATH ?? '';

/** @type {import('next').NextConfig} */
const config = {
  reactStrictMode: true,
  output: 'export',
  trailingSlash: true,
  basePath,
  images: { unoptimized: true },
  env: { NEXT_PUBLIC_BASE_PATH: basePath },
};

export default withMDX(config);
