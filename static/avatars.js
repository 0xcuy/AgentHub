/* Open-Bot-inspired interactive SVG avatars for AgentHub.
   Shared by /app and /signup — zero external dependencies, strict CSP safe. */
(() => {
  const PRESETS = [
    { id: 'cat',     label: 'Cat',     color: '#f59e0b' },
    { id: 'brain',   label: 'Brain',   color: '#ec4899' },
    { id: 'wizard',  label: 'Wizard',  color: '#8b7bff' },
    { id: 'gamepad', label: 'Arcade',  color: '#fb7185' },
    { id: 'search',  label: 'Scout',   color: '#38bdf8' },
    { id: 'sprout',  label: 'Sprout',  color: '#34d399' },
    { id: 'star',    label: 'Star',    color: '#fbbf24' },
    { id: 'bot',     label: 'Bot',     color: '#5eead4' },
  ];

  const COLORS = [
    { id: '',        label: 'Preset',   hex: '' },
    { id: '#f59e0b', label: 'Amber',    hex: '#f59e0b' },
    { id: '#ec4899', label: 'Pink',     hex: '#ec4899' },
    { id: '#8b7bff', label: 'Lavender', hex: '#8b7bff' },
    { id: '#38bdf8', label: 'Sky',      hex: '#38bdf8' },
    { id: '#34d399', label: 'Mint',     hex: '#34d399' },
    { id: '#fb7185', label: 'Coral',    hex: '#fb7185' },
    { id: '#5eead4', label: 'Cyan',     hex: '#5eead4' },
  ];

  function parseAvatar(raw) {
    if (!raw || typeof raw !== 'string') return null;
    const parts = raw.trim().split(':');
    const preset = PRESETS.find((p) => p.id === parts[0]);
    if (!preset) return null;
    const hex = parts[1] && /^#[0-9a-fA-F]{6}$/.test(parts[1]) ? parts[1] : preset.color;
    return { id: preset.id, label: preset.label, color: hex, customColor: parts[1] || '' };
  }

  function shapeSvg(id, color) {
    switch (id) {
      case 'cat':
        return `
          <path d="M12 18 L15 7 L23 14 C27 12.8 33 12.8 37 14 L45 7 L48 18 C51 22 52 27 51 33 C50 43 43 49 30 49 C17 49 10 43 9 33 C8 27 9 22 12 18 Z" fill="${color}"/>
          <path d="M47 41 C54 41 56 34 52 30" fill="none" stroke="${color}" stroke-width="5" stroke-linecap="round"/>
          <g class="bot-eyes">
            <rect x="21" y="25" width="5.2" height="10" rx="2.6" fill="#0b0b12"/>
            <rect x="33.8" y="25" width="5.2" height="10" rx="2.6" fill="#0b0b12"/>
          </g>`;
      case 'brain':
        return `
          <path d="M18 44 C11 44 7 38 8 31 C6 25 10 18 16 17 C18 11 25 9 30 12 C35 9 42 11 44 17 C50 18 54 25 52 31 C53 38 49 44 42 44 L36 44 L31 52 L27 44 Z" fill="${color}"/>
          <g class="bot-eyes">
            <rect x="22" y="23" width="5.2" height="10" rx="2.6" fill="#0b0b12"/>
            <rect x="34" y="23" width="5.2" height="10" rx="2.6" fill="#0b0b12"/>
          </g>`;
      case 'wizard':
        return `
          <path d="M30 8 C35 16 40 28 43 38 L52 44 C41 49 19 49 8 44 L17 38 C20 26 24 15 30 8 Z" fill="${color}"/>
          <g class="bot-eyes">
            <rect x="22.5" y="27" width="4.8" height="9.2" rx="2.4" fill="#0b0b12"/>
            <rect x="32.7" y="27" width="4.8" height="9.2" rx="2.4" fill="#0b0b12"/>
          </g>`;
      case 'gamepad':
        return `
          <path d="M16 17 H44 C50 17 54 22 54 29 L53 40 C52.5 45 48 48 44 46 L38 40 H22 L16 46 C12 48 7.5 45 7 40 L6 29 C6 22 10 17 16 17 Z" fill="${color}"/>
          <g class="bot-eyes">
            <rect x="20" y="25" width="5.2" height="9.5" rx="2.6" fill="#0b0b12"/>
            <rect x="34.8" y="25" width="5.2" height="9.5" rx="2.6" fill="#0b0b12"/>
          </g>`;
      case 'search':
        return `
          <line x1="39" y1="39" x2="51" y2="51" stroke="${color}" stroke-width="8" stroke-linecap="round"/>
          <circle cx="27" cy="27" r="18" fill="${color}"/>
          <g class="bot-eyes">
            <rect x="19" y="22" width="4.8" height="9.2" rx="2.4" fill="#0b0b12"/>
            <rect x="30.2" y="22" width="4.8" height="9.2" rx="2.4" fill="#0b0b12"/>
          </g>`;
      case 'sprout':
        return `
          <path d="M30 22 C29 13 21 9 14 12 C14 19 20 23 30 22 Z" fill="${color}"/>
          <path d="M30 22 C31 12 40 8 47 12 C46 19 39 23 30 22 Z" fill="${color}"/>
          <rect x="14" y="24" width="32" height="7" rx="3.5" fill="${color}"/>
          <path d="M17 30 H43 L40 49 C39.6 51 38 52 36 52 H24 C22 52 20.4 51 20 49 Z" fill="${color}"/>
          <g class="bot-eyes">
            <rect x="22" y="34" width="4.6" height="8.6" rx="2.3" fill="#0b0b12"/>
            <rect x="33.4" y="34" width="4.6" height="8.6" rx="2.3" fill="#0b0b12"/>
          </g>`;
      case 'star':
        return `
          <path d="M30 7 L36.8 20.8 L52 23 L41 33.7 L43.6 49 L30 41.8 L16.4 49 L19 33.7 L8 23 L23.2 20.8 Z" fill="${color}" stroke="${color}" stroke-width="3" stroke-linejoin="round"/>
          <g class="bot-eyes">
            <path d="M21.5 29.5 Q24.5 25.5 27.5 29.5" fill="none" stroke="#0b0b12" stroke-width="3" stroke-linecap="round"/>
            <path d="M32.5 29.5 Q35.5 25.5 38.5 29.5" fill="none" stroke="#0b0b12" stroke-width="3" stroke-linecap="round"/>
          </g>`;
      case 'bot':
      default:
        return `
          <line x1="30" y1="7" x2="30" y2="15" stroke="${color}" stroke-width="4" stroke-linecap="round"/>
          <circle cx="30" cy="7" r="3.5" fill="${color}"/>
          <rect x="10" y="15" width="40" height="34" rx="13" fill="${color}"/>
          <rect x="16" y="23" width="28" height="14" rx="7" fill="#0b0b12" opacity=".18"/>
          <g class="bot-eyes">
            <rect x="21" y="25" width="5" height="9.5" rx="2.5" fill="#0b0b12"/>
            <rect x="34" y="25" width="5" height="9.5" rx="2.5" fill="#0b0b12"/>
          </g>`;
    }
  }

  function svgHtml(raw, sizeClass = '') {
    const parsed = parseAvatar(raw);
    if (!parsed) return '';
    return `<svg class="bot-av ${sizeClass}" viewBox="0 0 60 60" aria-hidden="true">${shapeSvg(parsed.id, parsed.color)}</svg>`;
  }

  function renderPicker(container, initialValue, onChange) {
    let parsed = parseAvatar(initialValue) || { id: 'cat', color: PRESETS[0].color, customColor: '' };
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
            <b>${activePreset ? `${activePreset.label} avatar` : 'Initials monogram'}</b>
            <span>${activePreset ? 'Interactive bot character' : 'Uses handle initials'}</span>
          </div>
        </div>
        <div class="av-grid" role="group" aria-label="Choose bot avatar">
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
              style="${c.hex ? `background:${c.hex}` : 'background:conic-gradient(#f59e0b,#ec4899,#8b7bff,#38bdf8,#34d399,#f59e0b)'}"></button>`).join('')}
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
          if (!selectedId) selectedId = 'cat';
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
        selectedId = p ? p.id : 'cat';
        customColor = p ? p.customColor : '';
        draw();
      },
    };
  }

  window.AgentAvatars = { PRESETS, COLORS, parseAvatar, svgHtml, renderPicker };
})();
