(() => {
  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  // Pause/Play toggles for background looping videos
  document.querySelectorAll('.video-toggle').forEach((btn) => {
    const id = btn.getAttribute('aria-controls');
    const video = id ? document.getElementById(id) : null;
    if (!video) return;
    if (reduced) {
      video.pause();
      btn.setAttribute('aria-pressed', 'true');
      return;
    }
    btn.addEventListener('click', () => {
      if (video.paused) {
        video.play().catch(() => {});
        btn.setAttribute('aria-pressed', 'false');
        btn.setAttribute('aria-label', 'Pause background video');
      } else {
        video.pause();
        btn.setAttribute('aria-pressed', 'true');
        btn.setAttribute('aria-label', 'Play background video');
      }
    });
  });

  // Interactive CLI / Agent accordion + live Omarchy tiling panes
  const steps = {
    run: {
      topTitle: 'agent · ~/code/regina',
      topMeta: 'remote-dev · QUIC 1.8ms',
      topBody:
        '<span class="t-amber">▎</span> run the test suite in a split pane\n\n' +
        '<span class="t-green">✓</span> <strong>rgn run --name tests --bg -- cargo test</strong>\n' +
        '<span class="t-dim">  Started session 7f3e · labelled "tests"</span>\n\n' +
        '<span class="t-purple">∴</span> Streaming output · waiting for exit code<span class="t-cursor"></span>',
      botTitle: '>_ tests · cargo test',
      botMeta: 'running · pid 4192',
      botBody:
        '<span class="t-dim">running 81 tests</span>\n' +
        '<span class="t-green">test</span> transport::quic::fast_reconnect ... <span class="t-green">ok</span>\n' +
        '<span class="t-green">test</span> terminal::local_echo::sync      ... <span class="t-green">ok</span>\n' +
        '<span class="t-green">test</span> session::reattach::scrollback   ... <span class="t-green">ok</span>\n' +
        '<span class="t-dim">test result:</span> <span class="t-green">ok. 81 passed; 0 failed (0.41s)</span>',
    },
    read: {
      topTitle: 'agent · ~/code/regina',
      topMeta: 'remote-dev · QUIC 1.8ms',
      topBody:
        '<span class="t-amber">▎</span> check the last 40 lines of the tests pane\n\n' +
        '<span class="t-green">✓</span> <strong>rgn read tests --lines 40 --json</strong>\n' +
        '<span class="t-dim">  Returned 40 lines · exit_code: 0 · 0.9ms</span>\n\n' +
        '<span class="t-green">●</span> All 81 tests passed — ready to commit.<span class="t-cursor"></span>',
      botTitle: '>_ rgn read --json',
      botMeta: 'stdout · 214 bytes',
      botBody:
        '{\n' +
        '  <span class="t-blue">"session"</span>: <span class="t-amber">"tests"</span>,\n' +
        '  <span class="t-blue">"state"</span>: <span class="t-green">"done"</span>,\n' +
        '  <span class="t-blue">"exit_code"</span>: <span class="t-purple">0</span>,\n' +
        '  <span class="t-blue">"tail"</span>: <span class="t-amber">"ok. 81 passed; 0 failed (0.41s)"</span>\n' +
        '}',
    },
    send: {
      topTitle: 'agent · ~/code/regina',
      topMeta: 'remote-dev · QUIC 1.8ms',
      topBody:
        '<span class="t-amber">▎</span> send a command straight into the remote shell\n\n' +
        '<span class="t-green">✓</span> <strong>rgn send deploy "git status\\n"</strong>\n' +
        '<span class="t-dim">  Delivered 11 bytes to session "deploy"</span>\n\n' +
        '<span class="t-purple">∴</span> Watching remote pane for clean working tree<span class="t-cursor"></span>',
      botTitle: '>_ deploy · ~/code/regina',
      botMeta: 'remote-dev · synced',
      botBody:
        '<span class="t-blue">~/code/regina</span> <span class="t-dim">❯</span> git status\n' +
        'On branch <span class="t-green">main</span>\n' +
        'Your branch is up to date with <span class="t-dim">\'origin/main\'</span>.\n\n' +
        '<span class="t-green">nothing to commit, working tree clean</span>',
    },
    events: {
      topTitle: 'rgn events · telegram bridge',
      topMeta: 'live stream · jsonl',
      topBody:
        '<span class="t-green">✓</span> <strong>rgn events --follow --json</strong>\n' +
        '<span class="t-dim">  Routing blocked &amp; done events to Telegram</span>\n\n' +
        '<span class="t-amber">●</span> <strong>Blocked</strong> · infra · Allow rollout to eu-west?\n' +
        '<span class="t-green">●</span> <strong>Approved</strong> via Telegram reply · resuming…<span class="t-cursor"></span>',
      botTitle: '>_ event stream',
      botMeta: 'OSC 9 / Ghostty signals',
      botBody:
        '<span class="t-dim">09:41:08</span> <span class="t-amber">BLOCKED</span>  session=<span class="t-blue">infra</span>  prompt=<span class="t-amber">"Approve deploy?"</span>\n' +
        '<span class="t-dim">09:41:14</span> <span class="t-purple">REPLY</span>    source=<span class="t-blue">telegram</span> text=<span class="t-green">"yes"</span>\n' +
        '<span class="t-dim">09:41:15</span> <span class="t-green">WORKING</span>  session=<span class="t-blue">infra</span>  resumed\n' +
        '<span class="t-dim">09:41:29</span> <span class="t-green">DONE</span>     session=<span class="t-blue">infra</span>  exit=<span class="t-green">0</span>',
    },
    mesh: {
      topTitle: 'rgn ls · multi-host',
      topMeta: '3 hosts · QUIC mesh',
      topBody:
        '<span class="t-green">✓</span> <strong>rgn ls --all-hosts --json</strong>\n' +
        '<span class="t-dim">  Connected over Tailscale · 0ms local echo</span>\n\n' +
        '<span class="t-green">●</span> workstation   <span class="t-dim">2 panes · working</span>\n' +
        '<span class="t-green">●</span> build-box     <span class="t-dim">1 pane  · cargo test</span>\n' +
        '<span class="t-amber">●</span> gpu-node      <span class="t-dim">1 pane  · awaiting input</span><span class="t-cursor"></span>',
      botTitle: '>_ rgn --skill',
      botMeta: 'agent-ready CLI',
      botBody:
        '<span class="t-blue">HOST          SESSION    STATE    RTT</span>\n' +
        'workstation   claude     <span class="t-green">working</span>  0.2ms\n' +
        'build-box     tests      <span class="t-green">done</span>     1.8ms\n' +
        'gpu-node      eval       <span class="t-amber">blocked</span>  4.1ms',
    },
  };

  const topTitle = document.getElementById('pane-top-title');
  const topMeta = document.getElementById('pane-top-meta');
  const topBody = document.getElementById('pane-top-body');
  const botTitle = document.getElementById('pane-bot-title');
  const botMeta = document.getElementById('pane-bot-meta');
  const botBody = document.getElementById('pane-bot-body');

  const items = Array.from(document.querySelectorAll('.acc-item'));
  items.forEach((item) => {
    const btn = item.querySelector('.acc-trigger');
    if (!btn) return;
    btn.addEventListener('click', () => {
      items.forEach((other) => {
        const isCurrent = other === item;
        other.classList.toggle('active', isCurrent);
        const otherBtn = other.querySelector('.acc-trigger');
        if (otherBtn) otherBtn.setAttribute('aria-expanded', String(isCurrent));
      });
      const key = item.getAttribute('data-step');
      const data = key ? steps[key] : null;
      if (data && topTitle && topMeta && topBody && botTitle && botMeta && botBody) {
        topTitle.textContent = data.topTitle;
        topMeta.textContent = data.topMeta;
        topBody.innerHTML = data.topBody;
        botTitle.textContent = data.botTitle;
        botMeta.textContent = data.botMeta;
        botBody.innerHTML = data.botBody;
      }
    });
  });

  // Interactive platform pills in Section 5
  document.querySelectorAll('.platform-row').forEach((row) => {
    const pills = Array.from(row.querySelectorAll('.plat-pill'));
    pills.forEach((pill) => {
      pill.addEventListener('click', () => {
        pills.forEach((p) => p.classList.toggle('active', p === pill));
      });
    });
  });

  // Interactive host-aware remote file click preview in Section 3
  const rfToast = document.getElementById('rf-toast');
  const rfLinks = Array.from(document.querySelectorAll('.rf-link'));
  const rfCopy = {
    reconnect: '<span class="t-green">↗ Opened locally</span> <span class="t-dim">src/quic/reconnect.rs:142 from</span> <strong>build-box</strong> <span class="t-dim">· zero scp</span>',
    cargo: '<span class="t-green">↗ Opened locally</span> <span class="t-dim">Cargo.toml:18 from</span> <strong>build-box</strong> <span class="t-dim">· host resolved automatically</span>',
  };
  rfLinks.forEach((btn) => {
    btn.addEventListener('click', () => {
      rfLinks.forEach((b) => b.classList.toggle('active', b === btn));
      const key = btn.getAttribute('data-rf');
      if (rfToast && key && rfCopy[key]) rfToast.innerHTML = rfCopy[key];
    });
  });
})();
