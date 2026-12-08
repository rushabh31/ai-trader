import defaultMdxComponents from 'fumadocs-ui/mdx';
import { Tab, Tabs } from 'fumadocs-ui/components/tabs';
import { Step, Steps } from 'fumadocs-ui/components/steps';
import { Accordion, Accordions } from 'fumadocs-ui/components/accordion';
import type { MDXComponents } from 'mdx/types';
import { Agent } from './brand';
import { basePath } from '@/lib/shared';

/** A phone-sized screenshot from public/screenshots, narrow and centred (basePath-aware). */
export function PhoneShot({ name, alt }: { name: string; alt: string }) {
  return (
    // eslint-disable-next-line @next/next/no-img-element
    <img src={`${basePath}/screenshots/${name}.png`} alt={alt} width={320} className="mx-auto block rounded-xl border border-fd-border" />
  );
}

export function getMDXComponents(components?: MDXComponents) {
  return { ...defaultMdxComponents, Tab, Tabs, Step, Steps, Accordion, Accordions, Agent, PhoneShot, ...components } satisfies MDXComponents;
}

export const useMDXComponents = getMDXComponents;

declare global {
  type MDXProvidedComponents = ReturnType<typeof getMDXComponents>;
}
