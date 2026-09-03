import { useEffect, useState } from 'react'
import {
  ArrowDown,
  ArrowRight,
  Check,
  CheckCircle2,
  Clipboard,
  Download,
  CodeXml,
  Hammer,
  Layers3,
  MousePointer2,
  Network,
  RotateCcw,
  Search,
  ShieldCheck,
  TerminalSquare,
} from 'lucide-react'
import demoUrl from '../../docs/screenshots/dockersmith.gif'
import imagesUrl from '../../docs/screenshots/images.svg'
import applyUrl from '../../docs/screenshots/apply.svg'
import ForgeScene from './ForgeScene'

const repositoryUrl = 'https://github.com/Kardzhilov/DockerSmith'
const releasesUrl = `${repositoryUrl}/releases/latest`
const installCommand = 'curl -fsSLO https://raw.githubusercontent.com/Kardzhilov/DockerSmith/main/install.sh && less install.sh && sh install.sh'

const capabilities = [
  { icon: Search, number: '01', title: 'See what changed', text: 'Compare local and registry digests without pulling a single image layer.' },
  { icon: ShieldCheck, number: '02', title: 'Update without guessing', text: 'Recreate containers in place, preserve their configuration, and verify health.' },
  { icon: RotateCcw, number: '03', title: 'Roll back cleanly', text: 'If the replacement fails, DockerSmith restores the previous container automatically.' },
]

function App() {
  const [scrollProgress, setScrollProgress] = useState(0)
  const [copied, setCopied] = useState(false)

  useEffect(() => {
    let frame = 0
    const updateProgress = () => {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        const available = document.documentElement.scrollHeight - window.innerHeight
        setScrollProgress(available > 0 ? window.scrollY / available : 0)
      })
    }

    updateProgress()
    window.addEventListener('scroll', updateProgress, { passive: true })
    window.addEventListener('resize', updateProgress)
    return () => {
      cancelAnimationFrame(frame)
      window.removeEventListener('scroll', updateProgress)
      window.removeEventListener('resize', updateProgress)
    }
  }, [])

  const copyInstall = async () => {
    await navigator.clipboard.writeText(installCommand)
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1800)
  }

  return (
    <>
      <ForgeScene progress={scrollProgress} />
      <header className="site-header">
        <a className="brand" href="#top" aria-label="DockerSmith home">
          <span className="brand-mark"><Hammer size={18} strokeWidth={2.4} /></span>
          <span>DockerSmith</span>
        </a>
        <nav aria-label="Primary navigation">
          <a href="#capabilities">Capabilities</a>
          <a href="#interface">Interface</a>
          <a href="#install">Install</a>
        </nav>
        <a className="icon-link" href={repositoryUrl} target="_blank" rel="noreferrer" aria-label="DockerSmith on GitHub" title="GitHub repository">
          <CodeXml size={20} />
        </a>
      </header>

      <main>
        <section className="hero" id="top">
          <div className="eyebrow"><span className="status-dot" /> Docker control, forged in Rust</div>
          <h1><span>Docker</span><span>Smith</span></h1>
          <p className="hero-line">A sharper terminal<br />for every container.</p>
          <p className="hero-copy">Find stale images, ship safer updates, and reclaim disk space from one fast TUI. No dashboards. No agents. Just your Docker socket.</p>
          <div className="hero-actions">
            <a className="button button-primary" href="#install"><TerminalSquare size={18} /> Install now</a>
            <a className="button button-secondary" href={releasesUrl} target="_blank" rel="noreferrer"><Download size={18} /> Latest release</a>
          </div>
          <a className="scroll-cue" href="#capabilities"><ArrowDown size={16} /> Scroll to inspect</a>
        </section>

        <section className="proof-strip" aria-label="Project highlights">
          <div><strong>0</strong><span>layers pulled to check</span></div>
          <div><strong>6</strong><span>built-in themes</span></div>
          <div><strong>7</strong><span>release targets</span></div>
          <div><strong>∞</strong><span>Docker hosts</span></div>
        </section>

        <section className="capabilities" id="capabilities">
          <div className="section-heading">
            <span className="section-index">[ The safe update path ]</span>
            <h2>Know. Replace.<br />Recover.</h2>
          </div>
          <div className="capability-list">
            {capabilities.map(({ icon: Icon, number, title, text }) => (
              <article className="capability" key={number}>
                <span className="capability-number">{number}</span>
                <Icon size={25} strokeWidth={1.8} />
                <h3>{title}</h3>
                <p>{text}</p>
              </article>
            ))}
          </div>
        </section>

        <section className="interface" id="interface">
          <div className="interface-copy">
            <span className="section-index section-index-light">[ One terminal. The whole fleet. ]</span>
            <h2>Built for the<br />way operators work.</h2>
            <p>Keyboard-first when speed matters. Fully clickable when it doesn’t. Filter any list, inspect live stats, tail logs, switch hosts, and act without losing context.</p>
            <div className="feature-tags" aria-label="Interface features">
              <span><Layers3 size={15} /> Images + containers</span>
              <span><Network size={15} /> Multi-host</span>
              <span><MousePointer2 size={15} /> Mouse ready</span>
            </div>
          </div>
          <div className="terminal-window">
            <div className="terminal-bar"><span /><span /><span /><small>dockersmith · production</small></div>
            <img src={demoUrl} alt="DockerSmith browsing images, containers, disk space, and update progress" />
          </div>
        </section>

        <section className="details">
          <div className="details-image"><img src={imagesUrl} alt="DockerSmith images view showing versions, sources, sizes, and available updates" /></div>
          <div className="details-copy">
            <span className="section-index">[ Signal, not noise ]</span>
            <h2>Every image tells you what matters.</h2>
            <ul>
              <li><CheckCircle2 size={19} /> Version, origin, build date, and size at a glance</li>
              <li><CheckCircle2 size={19} /> Registry-aware checks for Docker Hub, GHCR, LSCR, and private registries</li>
              <li><CheckCircle2 size={19} /> Saved verdicts that survive restarts and stay isolated per host</li>
            </ul>
          </div>
        </section>

        <section className="install" id="install">
          <div className="install-copy">
            <span className="section-index section-index-light">[ From zero to TUI ]</span>
            <h2>Take the<br />controls.</h2>
            <p>Linux and macOS. x86_64, arm64, and ARMv7. The installer verifies the release checksum before touching your path.</p>
            <a className="text-link" href={releasesUrl} target="_blank" rel="noreferrer">Browse prebuilt binaries <ArrowRight size={17} /></a>
          </div>
          <div className="install-terminal">
            <div className="install-label"><span>Quick install</span><span>sh</span></div>
            <pre><code>{installCommand}</code></pre>
            <button className="copy-button" type="button" onClick={copyInstall} title="Copy install command">
              {copied ? <Check size={18} /> : <Clipboard size={18} />}<span>{copied ? 'Copied' : 'Copy'}</span>
            </button>
            <p>Review the downloaded script, then run it. DockerSmith installs to <code>~/.local/bin</code> by default.</p>
          </div>
        </section>

        <section className="rollback">
          <img src={applyUrl} alt="DockerSmith showing each stage of a safe container update" />
          <div>
            <ShieldCheck size={30} />
            <h2>Updates with an undo plan.</h2>
            <p>Inspect → pull → stop → recreate → start → verify → cleanup. Every step is visible, and failure restores the previous container.</p>
          </div>
        </section>
      </main>

      <footer>
        <div className="footer-brand"><Hammer size={20} /> DockerSmith</div>
        <p>MIT licensed. Built in Rust with Ratatui and Bollard.</p>
        <a href={repositoryUrl} target="_blank" rel="noreferrer">View source <ArrowRight size={15} /></a>
      </footer>
    </>
  )
}

export default App