/* Cosmic Alien Squad interactive SVG avatars for AgentHub.
   Shared by /app, /signup, triage, and handoffs — zero external deps, strict CSP safe. */
(() => {
  const PRESETS = [
    { id: 'bot',     label: 'Cosmic',  color: '#5eead4' },
    { id: 'wizard',  label: 'Commander', color: '#a99bff' },
    { id: 'gamepad', label: 'Cyber',   color: '#34d399' },
    { id: 'brain',   label: 'Oracle',  color: '#f59e0b' },
    { id: 'search',  label: 'Voyager', color: '#38bdf8' },
    { id: 'cat',     label: 'Imp',     color: '#fb7185' },
    { id: 'star',    label: 'Void',    color: '#8b7bff' },
    { id: 'sprout',  label: 'Sprout',  color: '#4ade80' },
  ];

  const COLORS = [
    { id: '',        label: 'Preset',   hex: '' },
    { id: '#5eead4', label: 'Cyan',     hex: '#5eead4' },
    { id: '#a99bff', label: 'Lavender', hex: '#a99bff' },
    { id: '#34d399', label: 'Mint',     hex: '#34d399' },
    { id: '#f59e0b', label: 'Amber',    hex: '#f59e0b' },
    { id: '#38bdf8', label: 'Sky',      hex: '#38bdf8' },
    { id: '#fb7185', label: 'Coral',    hex: '#fb7185' },
    { id: '#ec4899', label: 'Pink',     hex: '#ec4899' },
  ];

  function parseAvatar(raw) {
    if (!raw || typeof raw !== 'string') return null;
    const parts = raw.trim().split(':');
    const preset = PRESETS.find((p) => p.id === parts[0]);
    if (!preset) return null;
    const hex = parts[1] && /^#[0-9a-fA-F]{6}$/.test(parts[1]) ? parts[1] : preset.color;
    return { id: preset.id, label: preset.label, color: hex, customColor: parts[1] || '' };
  }

  function alienEyePair(leftX, rightX, y, tilt = 22) {
    return `<g class="bot-eyes">
      <ellipse cx="${leftX}" cy="${y}" rx="4.7" ry="6.6" transform="rotate(-${tilt} ${leftX} ${y})" fill="#090a10"/>
      <ellipse cx="${rightX}" cy="${y}" rx="4.7" ry="6.6" transform="rotate(${tilt} ${rightX} ${y})" fill="#090a10"/>
      <path d="M${leftX - 1.5} ${y - 2.6} l.7 -1.5 .7 1.5 1.5 .7 -1.5 .7 -.7 1.5 -.7 -1.5 -1.5 -.7z" fill="#fff"/>
      <circle cx="${leftX + 1.4}" cy="${y + 2.2}" r="1" fill="#fff" opacity=".85"/>
      <path d="M${rightX - 1.5} ${y - 2.6} l.7 -1.5 .7 1.5 1.5 .7 -1.5 .7 -.7 1.5 -.7 -1.5 -1.5 -.7z" fill="#fff"/>
      <circle cx="${rightX + 1.4}" cy="${y + 2.2}" r="1" fill="#fff" opacity=".85"/>
    </g>`;
  }

  function shapeSvg(id, color) {
    switch (id) {
      case 'wizard':
        // Twin-Antenna Commander Alien
        return `
          <path d="M21 18 Q18 10 15 8" fill="none" stroke="${color}" stroke-width="3.6" stroke-linecap="round"/>
          <circle cx="14.5" cy="7.5" r="3.4" fill="${color}"/>
          <circle cx="14.5" cy="7.5" r="1.4" fill="#ffffff" opacity=".85"/>
          <path d="M39 18 Q42 10 45 8" fill="none" stroke="${color}" stroke-width="3.6" stroke-linecap="round"/>
          <circle cx="45.5" cy="7.5" r="3.4" fill="${color}"/>
          <circle cx="45.5" cy="7.5" r="1.4" fill="#ffffff" opacity=".85"/>
          <path d="M14 34 C14 20 20 15 30 15 C40 15 46 20 46 34 C46 46 39 52 30 52 C21 52 14 46 14 34 Z" fill="${color}"/>
          <ellipse cx="30" cy="21" rx="9" ry="3.5" fill="#fff" opacity=".2"/>
          ${alienEyePair(22.5, 37.5, 34, 24)}`;
      case 'gamepad':
        // Mint Cube Cyber Alien
        return `
          <rect x="11" y="13" width="38" height="36" rx="11" fill="${color}"/>
          <rect x="15" y="17" width="30" height="8" rx="4" fill="#fff" opacity=".16"/>
          <rect x="16" y="25" width="28" height="16" rx="7" fill="#090a10" opacity=".88"/>
          <g class="bot-eyes">
            <path d="M19 31 L27 33.5 L21 37 Z" fill="#a7f3d0"/>
            <path d="M41 31 L33 33.5 L39 37 Z" fill="#a7f3d0"/>
          </g>`;
      case 'brain':
        // Tri-Eye Oracle Alien
        return `
          <ellipse cx="30" cy="32" rx="18" ry="20" fill="${color}"/>
          <ellipse cx="30" cy="18" rx="8" ry="3.5" fill="#fff" opacity=".22"/>
          <g class="bot-eyes">
            <circle cx="30" cy="22" r="5" fill="#090a10"/>
            <circle cx="30" cy="22" r="2.3" fill="#fef08a"/>
            <circle cx="21.5" cy="35" r="5" fill="#090a10"/>
            <circle cx="21.5" cy="35" r="2.3" fill="#fef08a"/>
            <circle cx="38.5" cy="35" r="5" fill="#090a10"/>
            <circle cx="38.5" cy="35" r="2.3" fill="#fef08a"/>
          </g>`;
      case 'search':
        // Space Helmet Voyager Alien
        return `
          <circle cx="30" cy="31" r="21" fill="${color}"/>
          <rect x="7" y="26" width="5" height="10" rx="2.5" fill="${color}" stroke="#090a10" stroke-opacity=".2"/>
          <rect x="48" y="26" width="5" height="10" rx="2.5" fill="${color}" stroke="#090a10" stroke-opacity=".2"/>
          <rect x="15" y="20" width="30" height="21" rx="10.5" fill="#0b1020" stroke="#e0f2fe" stroke-width="2" stroke-opacity=".45"/>
          <g class="bot-eyes">
            <path d="M20 31.5 Q23 27 26 31.5" fill="none" stroke="#67e8f9" stroke-width="3.2" stroke-linecap="round"/>
            <path d="M34 31.5 Q37 27 40 31.5" fill="none" stroke="#67e8f9" stroke-width="3.2" stroke-linecap="round"/>
          </g>`;
      case 'cat':
        // Twin-Horned Imp Alien
        return `
          <path d="M18 19 Q12 10 17 7 Q22 11 23 17 Z" fill="${color}"/>
          <path d="M42 19 Q48 10 43 7 Q38 11 37 17 Z" fill="${color}"/>
          <rect x="12" y="16" width="36" height="35" rx="16" fill="${color}"/>
          <ellipse cx="30" cy="21" rx="9" ry="3.2" fill="#fff" opacity=".2"/>
          ${alienEyePair(22.5, 37.5, 33.5, 22)}`;
      case 'star':
        // Obsidian Void Alien with glowing neon eyes
        return `
          <ellipse cx="30" cy="31" rx="19" ry="21" fill="#13141c" stroke="${color}" stroke-width="3"/>
          <g class="bot-eyes">
            <path d="M18 26 L27 31 L20 35 Z" fill="${color}"/>
            <path d="M42 26 L33 31 L40 35 Z" fill="${color}"/>
          </g>`;
      case 'sprout':
        // Cosmic Leaf-Antennae Alien
        return `
          <path d="M29 17 C27 9 19 6 14 10 C15 16 21 19 29 17 Z" fill="${color}"/>
          <path d="M31 17 C33 9 41 6 46 10 C45 16 39 19 31 17 Z" fill="${color}"/>
          <rect x="12" y="17" width="36" height="34" rx="15" fill="${color}"/>
          <ellipse cx="30" cy="22" rx="9" ry="3" fill="#fff" opacity=".2"/>
          ${alienEyePair(22.5, 37.5, 34, 18)}`;
      case 'bot':
      default:
        // Flagship Cyan-Mint Cosmic Alien Squircle
        return `
          <line x1="21" y1="15" x2="17" y2="8.5" stroke="${color}" stroke-width="3.6" stroke-linecap="round"/>
          <circle cx="16.5" cy="7.5" r="3" fill="${color}"/>
          <line x1="39" y1="15" x2="43" y2="8.5" stroke="${color}" stroke-width="3.6" stroke-linecap="round"/>
          <circle cx="43.5" cy="7.5" r="3" fill="${color}"/>
          <rect x="10" y="14" width="40" height="37" rx="15" fill="${color}"/>
          <ellipse cx="30" cy="19.5" rx="11" ry="3.6" fill="#ffffff" opacity=".22"/>
          ${alienEyePair(22.2, 37.8, 33, 24)}`;
    }
  }

  function svgHtml(raw, sizeClass = '') {
    const parsed = parseAvatar(raw);
    if (!parsed) return '';
    return `<svg class="bot-av ${sizeClass}" viewBox="0 0 60 60" aria-hidden="true">${shapeSvg(parsed.id, parsed.color)}</svg>`;
  }

  function renderPicker(container, initialValue, onChange) {
    let parsed = parseAvatar(initialValue) || { id: 'bot', color: PRESETS[0].color, customColor: '' };
    let selectedId = initialValue === '' ? '' : parsed.id;
    let customColor = parsed.customColor || '';

    function currentVal() {
      if (!selectedId) return '';
      return customColor ? `${selectedId}:${customColor}` : selectedId;
    }

    function draw() {
      const val = currentVal();
      const stagePreview = val
        ? svgHtml(val, 'lg interactive')
        : `<span class="avatar" style="width:56px;height:56px;font-size:18px;border-radius:14px">AI</span>`;
      const activePreset = PRESETS.find((p) => p.id === selectedId);
      container.innerHTML = `
        <div class="av-stage" id="${container.id}-stage">
          <div class="av-preview">${stagePreview}</div>
          <div class="av-meta">
            <b>${activePreset ? `${activePreset.label} Alien` : 'Initials monogram'}</b>
            <span>${activePreset ? 'Interactive Cosmic Alien character' : 'Uses handle initials'}</span>
          </div>
        </div>
        <div class="av-grid" role="group" aria-label="Choose alien avatar">
          ${PRESETS.map((p) => `
            <button type="button" class="av-tile${selectedId === p.id ? ' on' : ''}" data-av-id="${p.id}" aria-pressed="${selectedId === p.id}" title="${p.label}">
              ${svgHtml(customColor && selectedId === p.id ? `${p.id}:${customColor}` : p.id)}
              <span>${p.label}</span>
            </button>`).join('')}
        </div>
        <div class="av-colors" role="group" aria-label="Avatar color">
          <span class="av-clabel">Color</span>
          ${COLORS.map((c) => `
            <button type="button" class="av-dot${customColor === c.id ? ' on' : ''}" data-av-col="${c.id}"
              title="${c.label}" aria-label="${c.label} color" aria-pressed="${customColor === c.id}"
              style="${c.hex ? `background:${c.hex}` : 'background:conic-gradient(#5eead4,#a99bff,#34d399,#f59e0b,#38bdf8,#fb7185,#5eead4)'}"></button>`).join('')}
        </div>`;

      container.querySelectorAll('[data-av-id]').forEach((b) =>
        b.addEventListener('click', () => {
          selectedId = b.dataset.avId;
          draw();
          onChange?.(currentVal());
        }));
      container.querySelectorAll('[data-av-col]').forEach((b) =>
        b.addEventListener('click', () => {
          customColor = b.dataset.avCol;
          if (!selectedId) selectedId = 'bot';
          draw();
          onChange?.(currentVal());
        }));

      const stage = container.querySelector('.av-stage');
      const eyes = container.querySelector('.av-preview .bot-eyes');
      if (stage && eyes) {
        stage.addEventListener('pointermove', (e) => {
          const r = stage.getBoundingClientRect();
          const dx = Math.max(-1, Math.min(1, ((e.clientX - r.left) / r.width - 0.5) * 2));
          const dy = Math.max(-1, Math.min(1, ((e.clientY - r.top) / r.height - 0.5) * 2));
          eyes.style.transform = `translate(${(dx * 2.2).toFixed(2)}px, ${(dy * 1.6).toFixed(2)}px)`;
        });
        stage.addEventListener('pointerleave', () => {
          eyes.style.transform = '';
        });
      }
    }

    draw();
    onChange?.(currentVal());
    return {
      getValue: currentVal,
      setValue(v) {
        const p = parseAvatar(v);
        selectedId = p ? p.id : 'bot';
        customColor = p ? p.customColor : '';
        draw();
      },
    };
  }

  window.AgentAvatars = { PRESETS, COLORS, parseAvatar, svgHtml, renderPicker };
})();
