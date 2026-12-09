import type { Metadata } from 'next';
import Link from 'next/link';
import { agentColors, Logo, type AgentName } from '@/components/brand';
import { appName, basePath, repo } from '@/lib/shared';

export const metadata: Metadata = {
  title: { absolute: 'Ennead AI · AI agents trade your desk. Your limits decide.' },
  description: 'Ennead AI is a Rust trading desk where a news bot and an autopilot read the news and the chart, your limits in code decide, and paper trading is the default. Open source, MIT.',
};

const steps = ['You set the limits', 'Read', 'Judge', 'Check', 'Trade'];

const crew: [AgentName, string, string][] = [
  ['newsbot', 'News bot', 'Streams Alpaca news. A model judges each headline and rules in code decide whether a bracket order goes in.'],
  ['autopilot', 'Autopilot', 'Combines technicals, news sentiment and dividends on a timer, then applies your trading rules before acting.'],
  ['claude', 'Claude Code', 'Analyzes and reviews through a playbook. An order guard checks every Robinhood order first.'],
  ['you', 'You', 'Watch it all live, pause or stop any agent, and place your own orders from the ticket.'],
];

const pillars = [
  ['Limits live in code', 'You pick the rules (or a preset) in Settings. Size, daily caps, cooldowns, entry windows and an end-of-day flatten are checked in code before an order is sent, not left to a model.'],
  ['Paper by default', 'Out of the box nothing places an order. Real money needs the live host, an explicit flag and an opt-in per agent.'],
  ['Booked means realized', 'The agents page counts only closed trades. Open positions are shown apart and a simulation is labeled as not real.'],
  ['Your keys, your models', 'Connect Alpaca, then Typesafe (Jev), Claude or any OpenAI-compatible model in Settings, with a fallback order. One Rust binary, adt, runs it all.'],
];

function Shot({ name, alt }: { name: string; alt: string }) {
  return (
    <div className="overflow-hidden rounded-2xl border border-fd-border bg-fd-card shadow-2xl shadow-black/10">
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img src={`${basePath}/screenshots/${name}-light.png`} alt={alt} className="block w-full dark:hidden" />
      {/* eslint-disable-next-line @next/next/no-img-element */}
      <img src={`${basePath}/screenshots/${name}-dark.png`} alt={alt} className="hidden w-full dark:block" />
    </div>
  );
}

export default function HomePage() {
  return (
    <main className="relative flex-1 overflow-hidden">
      <div aria-hidden="true" className="pointer-events-none absolute inset-0 -z-10">
        <div className="absolute -left-40 -top-24 size-[560px] rounded-full bg-[radial-gradient(closest-side,rgba(129,140,234,0.26),transparent)]" />
        <div className="absolute -right-40 top-10 size-[560px] rounded-full bg-[radial-gradient(closest-side,rgba(87,191,155,0.18),transparent)]" />
        <div className="absolute inset-0 bg-[radial-gradient(rgba(16,24,40,0.12)_1px,transparent_1px)] bg-[size:22px_22px] [mask-image:linear-gradient(to_bottom,black,transparent_70%)] dark:bg-[radial-gradient(rgba(255,255,255,0.08)_1px,transparent_1px)]" />
      </div>

      <section className="mx-auto flex max-w-5xl flex-col items-center px-6 pb-10 pt-20 text-center">
        <Logo size={108} className="drop-shadow-[0_10px_30px_rgba(91,69,224,0.45)]" />
        <h1 aria-label={appName} className="mt-6 flex items-center gap-[0.22em] text-5xl font-bold tracking-[-0.04em] sm:text-7xl">
          <span aria-hidden="true">{appName.replace(/\s*AI$/, '')}</span>
          <span aria-hidden="true" className="rounded-2xl bg-[#9b87f5] px-[0.3em] pb-[0.12em] pt-[0.1em] text-[0.5em] tracking-normal text-[#17132f]">AI</span>
        </h1>
        <p className="mt-5 text-2xl text-fd-muted-foreground sm:text-3xl">
          AI agents trade your desk. <span className="font-semibold text-fd-primary">Your limits</span> decide.
        </p>
        <ol className="mt-6 flex flex-wrap items-center justify-center gap-2 text-sm">
          {steps.map((s, i) => (
            <li key={s} className="flex items-center gap-2">
              {i > 0 && <span className="text-fd-muted-foreground">→</span>}
              <span className={'rounded-full border px-3 py-1 ' + (i === 0 ? 'border-fd-primary/60 bg-fd-primary/10 text-fd-primary' : 'border-fd-border bg-fd-card text-fd-muted-foreground')}>
                {s}
              </span>
            </li>
          ))}
        </ol>
        <div className="mt-8 flex flex-wrap justify-center gap-3">
          <Link href="/docs/getting-started/quickstart" className="inline-flex items-center rounded-xl bg-fd-primary px-5 py-3 font-semibold text-fd-primary-foreground shadow-lg shadow-fd-primary/25 hover:opacity-90">
            Run it locally
          </Link>
          <a href={repo} className="inline-flex items-center rounded-xl border border-fd-border bg-fd-card px-5 py-3 font-semibold hover:bg-fd-accent">
            View on GitHub
          </a>
          <Link href="/docs" className="inline-flex items-center rounded-xl px-5 py-3 font-semibold text-fd-primary hover:underline">
            Read the docs →
          </Link>
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-6 pb-20">
        <Shot name="agents-d" alt="The Agents page: agent cards, the autopilot, live activity and booked profit by agent" />
        <p className="mt-3 text-center text-sm text-fd-muted-foreground">Demo mode with sample trades. The figures are not real results.</p>
      </section>

      <section className="mx-auto grid max-w-5xl gap-4 px-6 pb-20 sm:grid-cols-2">
        {pillars.map(([title, body]) => (
          <div key={title} className="rounded-2xl border border-fd-border bg-fd-card p-6">
            <h3 className="text-lg font-semibold">{title}</h3>
            <p className="mt-2 text-fd-muted-foreground">{body}</p>
          </div>
        ))}
      </section>

      <section className="mx-auto max-w-5xl px-6 pb-20">
        <h2 className="text-center text-3xl font-bold tracking-tight">Who acts on your account</h2>
        <div className="mt-8 grid gap-3 sm:grid-cols-2">
          {crew.map(([key, name, job]) => (
            <div key={key} className="rounded-xl border border-fd-border bg-fd-card p-4">
              <div className="flex items-center gap-2 font-semibold">
                <span className="size-2.5 rounded-full" style={{ background: agentColors[key] }} />
                {name}
              </div>
              <p className="mt-1.5 text-sm text-fd-muted-foreground">{job}</p>
            </div>
          ))}
        </div>
      </section>

      <section className="mx-auto max-w-6xl px-6 pb-20">
        <Shot name="chart-d" alt="The Chart page: candles with the agents' signals, a selected signal and the order ticket" />
        <p className="mt-3 text-center text-sm text-fd-muted-foreground">The Chart in demo mode, with simulated quotes.</p>
      </section>

      <section className="mx-auto max-w-3xl px-6 pb-20">
        <h2 className="text-center text-3xl font-bold tracking-tight">Try it with no keys</h2>
        <p className="mt-2 text-center text-fd-muted-foreground">Rust is all you need. Demo mode simulates the market.</p>
        <pre className="mt-6 overflow-x-auto rounded-xl border border-fd-border bg-fd-card p-5 text-left font-mono text-sm leading-relaxed">
          <code>{`git clone ${repo}.git && cd ennead.ai
cargo build --release
ADT_ENV_FILE=/dev/null DESK_DEMO_MODE=true DESK_START_NEWSBOT=false ./target/release/adt desk`}</code>
        </pre>
        <p className="mt-3 text-center text-sm text-fd-muted-foreground">
          Then open <code>http://127.0.0.1:8000/</code>.
        </p>
      </section>

      <footer className="border-t border-fd-border px-6 py-8 text-center text-sm text-fd-muted-foreground">
        <p>
          Educational software. Trading involves risk of loss and nothing here is investment advice. Paper is the default; live
          trading has never been exercised against a real account.
        </p>
        <p className="mt-2">
          MIT License · <a className="hover:text-fd-foreground" href={repo}>GitHub</a> ·{' '}
          <Link className="hover:text-fd-foreground" href="/docs">Docs</Link>
        </p>
      </footer>
    </main>
  );
}
