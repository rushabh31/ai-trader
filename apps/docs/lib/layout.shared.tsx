import type { BaseLayoutProps } from 'fumadocs-ui/layouts/shared';
import { Brand } from '@/components/brand';
import { appName, repo } from './shared';

export function baseOptions(): BaseLayoutProps {
  return {
    nav: { title: <Brand name={appName} /> },
    githubUrl: repo,
    links: [{ text: 'Docs', url: '/docs', active: 'nested-url' }],
  };
}
