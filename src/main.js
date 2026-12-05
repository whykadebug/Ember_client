const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (selector) => document.querySelector(selector);
const $$ = (selector) => [...document.querySelectorAll(selector)];
const categories = {
  mods: "mod",
  modpacks: "modpack",
  shaders: "shader",
  packs: "resourcepack",
};
const supportedLoaders = new Set(["Vanilla", "Fabric", "Quilt", "Forge"]);
const modLoaders = new Set(["Fabric", "Quilt", "Forge"]);
let settings;
let saveFeedbackTimer;
let accountBusy = false;
let activeSkinUsername = null;
let category = "mods";
let searchSequence = 0;
let searchTimer;
let launchBusy = false;
let installBusy = false;
let editingBuildIndex = null;
let editingBuildCoverImage = null;
let editingBuildCoverPositionX = 50;
let editingBuildCoverPositionY = 50;
let editingBuildCoverZoom = 100;
let coverImageReadTask = Promise.resolve();
let coverImageError = "";
let coverReadSequence = 0;
let minecraftVersionsLoading = false;
let minecraftVersionsLoaded = false;
let minecraftVersions = [];
let refreshVersionSuggestions;
let javaVersionsLoading = false;
let javaVersionsLoaded = false;
let javaVersions = [];
let refreshJavaSuggestions;
let styledSelectSequence = 0;
const styledSelects = new WeakMap();
const startupSplashStartedAt = performance.now();

async function dismissStartupSplash() {
  const splash = $("#startup-splash");
  if (!splash) return;
  const reducedMotion = settings?.disable_animations
    || window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const minimumDuration = reducedMotion ? 0 : 1500;
  const remaining = minimumDuration - (performance.now() - startupSplashStartedAt);
  if (remaining > 0) await new Promise((resolve) => window.setTimeout(resolve, remaining));

  const app = splash.parentElement;
  const logo = app?.querySelector(".logo");
  const splashImage = splash.querySelector(".splash-emblem img");
  const logoImage = logo?.querySelector("img");
  let logoTransferred = false;

  if (!reducedMotion && logo && splashImage && logoImage && logo.getClientRects().length > 0) {
    splashImage.getAnimations().forEach((animation) => animation.cancel());
    const source = splashImage.getBoundingClientRect();
    const target = logoImage.getBoundingClientRect();
    if (source.width > 0 && target.width > 0) {
      const translateX = target.left + target.width / 2 - (source.left + source.width / 2);
      const translateY = target.top + target.height / 2 - (source.top + source.height / 2);
      const transform = `translate(${translateX}px, ${translateY}px) scale(${target.width / source.width})`;

      splash.classList.add("transferring");
      const flight = splashImage.animate([
        { transform: "translate(0, 0) scale(1)", opacity: 1, offset: 0 },
        { transform, opacity: 1, offset: 0.76 },
        { transform, opacity: 0, offset: 1 },
      ], { duration: 760, easing: "cubic-bezier(.22,.75,.22,1)", fill: "forwards" });
      await flight.finished;
      logo.classList.add("logo-arrived");
      logoTransferred = true;
    }
  }

  if (!logoTransferred) logo?.classList.add("logo-arrived");
  splash.classList.add("leaving");
  if (reducedMotion) {
    splash.remove();
    app?.removeAttribute("inert");
    return;
  }
  await new Promise((resolve) => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      splash.removeEventListener("transitionend", onTransitionEnd);
      resolve();
    };
    const onTransitionEnd = (event) => {
      if (event.target === splash && event.propertyName === "opacity") finish();
    };
    splash.addEventListener("transitionend", onTransitionEnd);
    window.setTimeout(finish, 500);
  });
  splash.remove();
  app?.removeAttribute("inert");
}

function currentBuild() {
  return settings?.builds?.[settings.selected] ?? null;
}

function normalizeAccountSettings() {
  const accounts = [];
  const seen = new Set();
  for (const value of Array.isArray(settings.accounts) ? settings.accounts : []) {
    if (typeof value !== "string") continue;
    const name = value.trim();
    const key = name.toLowerCase();
    if (name && !seen.has(key)) {
      accounts.push(name);
      seen.add(key);
    }
  }
  const username = String(settings.username ?? "").trim();
  if (username && !seen.has(username.toLowerCase())) accounts.push(username);
  if (!accounts.length) accounts.push("whyka");
  settings.accounts = accounts;
  const selected = Number(settings.selected_account);
  settings.selected_account = Number.isInteger(selected) && selected >= 0 && selected < accounts.length
    ? selected
    : 0;
  settings.username = accounts[settings.selected_account];
}

function updateAccountForm() {
  const username = settings.username || "Player";
  const initial = [...username][0]?.toUpperCase() ?? "?";
  $("#accountTriggerName").textContent = username;
  $("#accountAvatarInitial").textContent = initial;
  $("#accountMenuUsername").textContent = username;
  $("#accountMenuAvatarInitial").textContent = initial;

  const list = $("#accountList");
  list.replaceChildren();
  settings.accounts.forEach((name, index) => {
    const account = document.createElement("button");
    account.type = "button";
    account.className = "account-option";
    account.dataset.accountIndex = String(index);
    account.setAttribute("aria-pressed", String(index === settings.selected_account));
    account.disabled = accountBusy;
    account.textContent = name;
    list.append(account);
  });
  $("#addAccount").disabled = accountBusy;
  $("#removeAccount").disabled = accountBusy || settings.accounts.length <= 1;
}

function setAccountStatus(message, isError = false) {
  const status = $("#accountStatus");
  status.textContent = message;
  status.dataset.error = String(isError);
}

function accountSnapshot() {
  return {
    accounts: [...settings.accounts],
    selected_account: settings.selected_account,
    username: settings.username,
  };
}

async function persistAccountChanges(previous) {
  if (accountBusy) return false;
  accountBusy = true;
  updateAccountForm();
  updatePlayerSkin(settings.username);
  $("#save").disabled = true;
  try {
    await saveSettings();
    return true;
  } catch (error) {
    settings.accounts = previous.accounts;
    settings.selected_account = previous.selected_account;
    settings.username = previous.username;
    updateAccountForm();
    updatePlayerSkin(settings.username);
    setAccountStatus(`Failed to save settings: ${error}`, true);
    return false;
  } finally {
    accountBusy = false;
    updateAccountForm();
    $("#save").disabled = false;
  }
}

function showDefaultPlayerSkin(username) {
  const canvas = $("#playerSkin");
  canvas.hidden = true;
  $("#skinFallback").hidden = false;
  canvas.setAttribute("aria-label", `Player skin for ${username || "player"} unavailable`);
}

async function drawPlayerSkin(textureData, username, slim) {
  const image = new Image();
  image.src = textureData;
  await image.decode();
  if (username.toLowerCase() !== activeSkinUsername) return;

  const canvas = $("#playerSkin");
  const context = canvas.getContext("2d");
  if (!context || image.naturalWidth < 64 || image.naturalHeight < 32) {
    throw new Error("Unsupported Minecraft skin texture");
  }

  const modernSkin = image.naturalHeight >= 64;
  const armWidth = slim ? 3 : 4;
  const rightArmX = slim ? 1 : 0;
  const leftArmX = 16 - armWidth;
  const draw = (sx, sy, sw, sh, dx, dy, dw, dh) => {
    context.drawImage(image, sx, sy, sw, sh, dx, dy, dw, dh);
  };
  context.clearRect(0, 0, canvas.width, canvas.height);
  context.imageSmoothingEnabled = false;

  draw(8, 8, 8, 8, 4, 0, 8, 8);
  draw(44, 20, armWidth, 12, rightArmX, 8, armWidth, 12);
  draw(20, 20, 8, 12, 4, 8, 8, 12);
  draw(modernSkin ? 36 : 44, modernSkin ? 52 : 20, armWidth, 12, leftArmX, 8, armWidth, 12);
  draw(4, 20, 4, 12, 4, 20, 4, 12);
  draw(modernSkin ? 20 : 4, modernSkin ? 52 : 20, 4, 12, 8, 20, 4, 12);

  if (modernSkin) {
    draw(40, 8, 8, 8, 4, 0, 8, 8);
    draw(44, 36, armWidth, 12, rightArmX, 8, armWidth, 12);
    draw(20, 36, 8, 12, 4, 8, 8, 12);
    draw(52, 52, armWidth, 12, leftArmX, 8, armWidth, 12);
    draw(4, 36, 4, 12, 4, 20, 4, 12);
    draw(4, 52, 4, 12, 8, 20, 4, 12);
  }

  canvas.setAttribute("aria-label", `Minecraft skin for ${username}`);
  canvas.hidden = false;
  $("#skinFallback").hidden = true;
}

function updatePlayerSkin(username) {
  const normalizedUsername = String(username ?? "").trim();
  const key = normalizedUsername.toLowerCase();
  if (key === activeSkinUsername) return;
  activeSkinUsername = key;
  showDefaultPlayerSkin(normalizedUsername);
  if (!key) return;

  invoke("load_player_skin", { username: normalizedUsername })
    .then(async (skin) => {
      if (key !== activeSkinUsername || !skin?.texture_data) return;
      await drawPlayerSkin(skin.texture_data, normalizedUsername, skin.slim);
    })
    .catch((error) => {
      if (key !== activeSkinUsername) return;
      appendLog(`Failed to load Minecraft skin for ${normalizedUsername}: ${error}`);
    });
}

function setStatus(message, progress = null, isError = false) {
  const status = $(".status");
  if (status) {
    status.textContent = message;
    status.dataset.error = String(isError);
  }
  if (progress !== null) {
    const bar = $(".bar i");
    if (bar) bar.style.width = `${Math.max(0, Math.min(1, progress)) * 100}%`;
  }
}

function applyTheme(theme) {
  const root = document.documentElement;
  root.dataset.theme = theme === "light" ? "light" : "dark";
  root.style.colorScheme = root.dataset.theme;
  const logo = root.dataset.theme === "light"
    ? "assets/ember-clover-dark.png"
    : "assets/ember-clover-light.png";
  root.querySelectorAll(".splash-emblem img, .logo img").forEach((image) => {
    if (image.getAttribute("src") !== logo) image.setAttribute("src", logo);
  });
}

function applyMotionPreference(disabled) {
  const root = document.documentElement;
  const mode = disabled ? "off" : "on";
  if (root.dataset.motion === mode) return;
  root.dataset.motion = mode;
  window.__setEmberMotion?.(disabled);
}

function appendLog(message) {
  const term = $("#term");
  if (!term) return;
  const line = document.createElement("div");
  const lower = String(message).toLowerCase();
  const level = lower.includes("error") || lower.includes("failed")
    ? "e"
    : lower.includes("warn")
      ? "w"
      : "i";
  line.className = "ln";
  line.dataset.l = level;
  const text = document.createElement("span");
  text.textContent = String(message);
  line.append(text);
  term.append(line);
  const maxLines = settings?.log_limit ?? 3000;
  while (term.children.length > maxLines) term.firstElementChild.remove();
  term.scrollTop = term.scrollHeight;
}

async function saveSettings() {
  await invoke("save_settings", { settings });
}

function setSelected(index) {
  if (!settings?.builds?.length) return;
  settings.selected = (index + settings.builds.length) % settings.builds.length;
  saveSettings().then(render).catch((error) => {
    setStatus(`Failed to save settings: ${error}`, null, true);
  });
}

async function readPngCover(file) {
  const maxBytes = 2 * 1024 * 1024;
  if (file.size > maxBytes) throw new Error("Image must be 2 MB or smaller.");

  const bytes = new Uint8Array(await file.arrayBuffer());
  const pngSignature = [137, 80, 78, 71, 13, 10, 26, 10];
  const isPng = pngSignature.every((byte, index) => bytes[index] === byte);
  const isJpeg = bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff;
  if (!isPng && !isJpeg) {
    throw new Error("Choose a valid PNG or JPG image.");
  }
  if (isPng) {
    if (bytes.length < 24) throw new Error("Choose a valid PNG image.");
    const header = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const width = header.getUint32(16);
    const height = header.getUint32(20);
    if (!width || !height || width > 4096 || height > 4096 || width * height > 16_777_216) {
      throw new Error("Image dimensions must not exceed 4096 × 4096 pixels.");
    }
  }

  const readerResult = await new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.addEventListener("load", () => resolve(reader.result));
    reader.addEventListener("error", () => reject(reader.error ?? new Error("Could not read image.")));
    reader.readAsDataURL(file);
  });
  const readerDataUrl = String(readerResult);
  const dataUrl = `data:${isPng ? "image/png" : "image/jpeg"};base64,${readerDataUrl.slice(readerDataUrl.indexOf(",") + 1)}`;
  const image = new Image();
  image.src = dataUrl;
  await image.decode();
  if (!image.naturalWidth || !image.naturalHeight
      || image.naturalWidth > 4096 || image.naturalHeight > 4096
      || image.naturalWidth * image.naturalHeight > 16_777_216) {
    throw new Error("Image dimensions must not exceed 4096 × 4096 pixels.");
  }
  if (isPng) {
    const header = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (image.naturalWidth !== header.getUint32(16) || image.naturalHeight !== header.getUint32(20)) {
      throw new Error("PNG image dimensions do not match its header.");
    }
  }
  return dataUrl;
}

function updateCoverPreview(dialog, coverImage, positionX, positionY, zoom) {
  const preview = dialog.querySelector("#build-cover-preview");
  const empty = dialog.querySelector("#build-cover-empty");
  const remove = dialog.querySelector("#remove-build-cover");
  const positionControls = dialog.querySelectorAll(".cover-position-control input");
  preview.hidden = !coverImage;
  empty.hidden = Boolean(coverImage);
  remove.disabled = !coverImage;
  positionControls.forEach((control) => {
    control.disabled = !coverImage;
  });
  if (coverImage) {
    preview.src = coverImage;
    preview.style.objectPosition = `${positionX}% ${positionY}%`;
    preview.style.transform = `scale(${zoom / 100})`;
  }
  else {
    preview.removeAttribute("src");
    preview.style.removeProperty("transform");
  }
}

function buildCard(build, index) {
  const card = document.createElement("article");
  card.className = "card";
  card.style.setProperty("--c", "linear-gradient(135deg,#ffd23f,#ff2e7e)");
  card.style.setProperty("--g", "linear-gradient(135deg,#ff7a1a,#ff2e7e)");

  const cover = document.createElement("div");
  cover.className = "cover";
  if (build.cover_image) {
    const image = document.createElement("img");
    image.className = "cover-image";
    image.src = build.cover_image;
    image.alt = "";
    image.loading = "lazy";
    const positionX = Math.min(100, Math.max(0, Number(build.cover_position_x ?? 50)));
    const positionY = Math.min(100, Math.max(0, Number(build.cover_position_y ?? 50)));
    const zoom = Math.min(200, Math.max(50, Number(build.cover_zoom ?? 100)));
    image.style.objectPosition = `${positionX}% ${positionY}%`;
    image.style.transform = `scale(${zoom / 100})`;
    cover.append(image);
  }
  const title = document.createElement("h3");
  title.textContent = build.name;
  const meta = document.createElement("div");
  meta.className = "meta";
  for (const value of [build.version, build.loader]) {
    const chip = document.createElement("span");
    chip.className = "chip a";
    chip.textContent = value;
    meta.append(chip);
  }
  const info = document.createElement("p");
  info.textContent = `${Math.floor((build.playtime_secs ?? 0) / 3600)}h ${Math.floor(((build.playtime_secs ?? 0) % 3600) / 60)}m`;
  const actions = document.createElement("div");
  actions.className = "acts";
  const select = document.createElement("button");
  select.className = "mini hot";
  select.textContent = index === settings.selected ? "Selected" : "Select";
  select.addEventListener("click", () => setSelected(index));
  const play = document.createElement("button");
  play.className = "mini";
  play.textContent = "Play";
  play.addEventListener("click", () => {
    setSelected(index);
    $("#play .play").click();
  });
  const edit = document.createElement("button");
  edit.className = "mini";
  edit.textContent = "Edit";
  edit.addEventListener("click", () => showBuildDialog(index));
  const remove = document.createElement("button");
  remove.className = "mini";
  remove.textContent = "Remove";
  remove.disabled = settings.builds.length <= 1;
  remove.addEventListener("click", async () => {
    if (settings.builds.length <= 1 || !window.confirm(`Remove build "${build.name}" from the launcher?`)) return;
    settings.builds.splice(index, 1);
    if (settings.selected > index) settings.selected -= 1;
    else if (settings.selected === index) settings.selected = Math.min(index, settings.builds.length - 1);
    try {
      await saveSettings();
      await render();
    } catch (error) {
      setStatus(`Failed to remove build: ${error}`, null, true);
    }
  });
  actions.append(select, play, edit, remove);
  card.append(cover, title, meta, info, actions);
  return card;
}

function updateBuildSummary() {
  const build = currentBuild();
  const title = $("#play .info h1");
  const chips = $$("#play .chips .chip");
  const counter = $("#build-counter");
  const stats = $$("#play .stat b");
  const grid = $('[data-p="instances"]');
  const libraryBuildSub = $("#library-build-sub");
  if (!build) return;

  if (title) title.textContent = build.name;
  if (chips[0]) chips[0].textContent = build.version;
  if (chips[1]) chips[1].textContent = build.loader;
  if (libraryBuildSub) libraryBuildSub.textContent = `${build.name} · ${build.version} · ${build.loader}`;
  if (counter) counter.textContent = `Build ${settings.selected + 1} of ${settings.builds.length}`;
  if (stats[0]) stats[0].textContent = `${Math.floor((build.playtime_secs ?? 0) / 3600)}h ${Math.floor(((build.playtime_secs ?? 0) % 3600) / 60)}m`;
  if (stats[2]) stats[2].textContent = `${(build.ram_mb / 1024).toFixed(1)} GB`;

  if (grid) {
    grid.replaceChildren();
    settings.builds.forEach((instance, index) => grid.append(buildCard(instance, index)));
    const add = document.createElement("button");
    add.className = "card add";
    add.innerHTML = "<span>+</span>New build";
    add.addEventListener("click", () => showBuildDialog());
    grid.append(add);
  }
}

function loadMinecraftVersions() {
  if (minecraftVersionsLoaded || minecraftVersionsLoading) return;
  minecraftVersionsLoading = true;
  invoke("list_minecraft_versions")
    .then((versions) => {
      minecraftVersions = versions
        .filter((item) => item.kind === "release" && isGameVersionAtLeast(item.id, [1, 16, 5]))
        .map((item) => item.id);
      minecraftVersionsLoaded = true;
      refreshVersionSuggestions?.();
    })
    .catch((error) => appendLog(`Failed to load Minecraft versions: ${error}`))
    .finally(() => {
      minecraftVersionsLoading = false;
    });
}

function attachSuggestionList(input, list, wrapper, {
  getItems,
  getLabel = (item) => String(item),
  getValue = (item) => String(item),
  getSearch = (item) => getLabel(item),
  normalizeQuery = (query) => query,
  onFocus,
}) {
  let activeIndex = -1;
  let matches = [];

  function close() {
    list.hidden = true;
    input.setAttribute("aria-expanded", "false");
    input.removeAttribute("aria-activedescendant");
    activeIndex = -1;
  }

  function selectItem(item) {
    input.value = getValue(item);
    close();
    input.dispatchEvent(new Event("change", { bubbles: true }));
  }

  function render() {
    const query = normalizeQuery(input.value.trim().toLowerCase());
    matches = getItems()
      .filter((item) => !query || getSearch(item).toLowerCase().includes(query))
      .slice(0, 20);
    list.replaceChildren();
    input.removeAttribute("aria-activedescendant");
    activeIndex = -1;
    for (const [index, item] of matches.entries()) {
      const option = document.createElement("button");
      option.type = "button";
      option.className = "version-option";
      option.id = `${list.id}-option-${index}`;
      option.setAttribute("role", "option");
      option.setAttribute("aria-selected", "false");
      option.textContent = getLabel(item);
      option.addEventListener("pointerdown", (event) => event.preventDefault());
      option.addEventListener("click", () => selectItem(item));
      list.append(option);
    }
    list.hidden = matches.length === 0;
    input.setAttribute("aria-expanded", String(!list.hidden));
  }

  function setActive(index) {
    const options = [...list.querySelectorAll(".version-option")];
    if (!options.length) return;
    activeIndex = (index + options.length) % options.length;
    options.forEach((option, optionIndex) => {
      const active = optionIndex === activeIndex;
      option.classList.toggle("active", active);
      option.setAttribute("aria-selected", String(active));
    });
    input.setAttribute("aria-activedescendant", options[activeIndex].id);
    options[activeIndex].scrollIntoView({ block: "nearest" });
  }

  input.addEventListener("focus", () => {
    onFocus?.();
    render();
  });
  input.addEventListener("input", render);
  input.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      if (list.hidden) render();
      if (!list.hidden) {
        event.preventDefault();
        setActive(activeIndex + (event.key === "ArrowDown" ? 1 : -1));
      }
    } else if (event.key === "Enter" && activeIndex >= 0) {
      event.preventDefault();
      selectItem(matches[activeIndex]);
    } else if (event.key === "Escape" && !list.hidden) {
      event.preventDefault();
      close();
    }
  });
  document.addEventListener("pointerdown", (event) => {
    if (!wrapper.contains(event.target)) close();
  });

  return render;
}

function enhanceStyledSelect(select) {
  if (styledSelects.has(select)) return;

  const wrapper = document.createElement("div");
  wrapper.className = "styled-select";
  if (!select.id) select.id = `styled-select-${++styledSelectSequence}`;
  select.classList.add("styled-select-native");
  select.setAttribute("aria-hidden", "true");
  select.tabIndex = -1;
  select.insertAdjacentElement("afterend", wrapper);

  const trigger = document.createElement("button");
  trigger.type = "button";
  trigger.className = "styled-select-trigger";
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  if (select.getAttribute("aria-label")) {
    trigger.setAttribute("aria-label", select.getAttribute("aria-label"));
  }
  if (select.id) trigger.setAttribute("aria-controls", `${select.id}-options`);
  const label = document.createElement("span");
  const arrow = document.createElement("span");
  arrow.className = "styled-select-arrow";
  arrow.setAttribute("aria-hidden", "true");
  arrow.textContent = "▼";
  trigger.append(label, arrow);

  const menu = document.createElement("div");
  menu.className = "styled-select-menu";
  menu.id = `${select.id}-options`;
  menu.setAttribute("role", "listbox");
  menu.hidden = true;
  wrapper.append(trigger, menu);

  let activeIndex = -1;
  function close() {
    menu.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    trigger.removeAttribute("aria-activedescendant");
    activeIndex = -1;
  }
  function setActive(index) {
    const options = [...menu.querySelectorAll(".styled-select-option")];
    if (!options.length) return;
    activeIndex = (index + options.length) % options.length;
    options.forEach((option, optionIndex) => {
      option.classList.toggle("active", optionIndex === activeIndex);
    });
    trigger.setAttribute("aria-activedescendant", options[activeIndex].id);
    options[activeIndex].scrollIntoView({ block: "nearest" });
  }
  function choose(index) {
    const option = select.options[index];
    if (!option) return;
    select.value = option.value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
    close();
    trigger.focus();
  }
  function refresh() {
    const selectedIndex = select.selectedIndex;
    label.textContent = select.options[selectedIndex]?.textContent ?? "";
    activeIndex = -1;
    trigger.removeAttribute("aria-activedescendant");
    menu.replaceChildren();
    [...select.options].forEach((option, index) => {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "styled-select-option";
      item.id = `${menu.id}-option-${index}`;
      item.setAttribute("role", "option");
      item.setAttribute("aria-selected", String(index === selectedIndex));
      item.textContent = option.textContent;
      item.addEventListener("pointerdown", (event) => event.preventDefault());
      item.addEventListener("click", () => choose(index));
      menu.append(item);
    });
  }
  function open() {
    refresh();
    menu.hidden = false;
    trigger.setAttribute("aria-expanded", "true");
    setActive(Math.max(0, select.selectedIndex));
  }

  trigger.addEventListener("click", () => {
    if (menu.hidden) open();
    else close();
  });
  trigger.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (menu.hidden) open();
      else setActive(activeIndex + (event.key === "ArrowDown" ? 1 : -1));
    } else if ((event.key === "Enter" || event.key === " ") && !menu.hidden) {
      event.preventDefault();
      choose(activeIndex);
    } else if (event.key === "Escape" && !menu.hidden) {
      event.preventDefault();
      close();
    }
  });
  select.addEventListener("change", refresh);
  document.addEventListener("pointerdown", (event) => {
    if (!wrapper.contains(event.target)) close();
  });
  styledSelects.set(select, { refresh });
  refresh();
}

function syncStyledSelect(select) {
  styledSelects.get(select)?.refresh();
}

function attachVersionSuggestions(dialog) {
  const select = dialog.querySelector('[name="version"]');
  const renderSuggestions = () => {
    const selected = select.value;
    const versions = [];
    if (selected) versions.push(selected);
    minecraftVersions.forEach((version) => {
      if (!versions.includes(version)) versions.push(version);
    });
    select.replaceChildren();
    versions.forEach((version) => select.add(new Option(version, version)));
    if (selected) select.value = selected;
    syncStyledSelect(select);
  };
  refreshVersionSuggestions = () => {
    renderSuggestions();
  };
  renderSuggestions();
}

function isGameVersionAtLeast(version, minimum) {
  const parts = version.split(".").map(Number);
  if (!parts.length || parts.some((part) => !Number.isInteger(part))) return false;
  for (let index = 0; index < minimum.length; index += 1) {
    const actual = parts[index] ?? 0;
    if (actual !== minimum[index]) return actual > minimum[index];
  }
  return true;
}

function loadJavaVersions() {
  if (javaVersionsLoaded || javaVersionsLoading) return;
  javaVersionsLoading = true;
  invoke("detect_java_versions")
    .then((javas) => {
      javaVersions = javas;
      javaVersionsLoaded = true;
      refreshJavaSuggestions?.();
    })
    .catch((error) => appendLog(`Failed to detect Java versions: ${error}`))
    .finally(() => {
      javaVersionsLoading = false;
    });
}

function attachJavaSuggestions() {
  const input = $("#javaPath");
  const wrapper = input.closest(".version-combobox");
  const list = $("#java-path-suggestions");
  const renderSuggestions = attachSuggestionList(input, list, wrapper, {
    getItems: () => javaVersions,
    getLabel: ([major, path]) => `Java ${major} — ${path}`,
    getValue: ([, path]) => path,
    getSearch: ([major, path]) => `${major} ${path}`,
    normalizeQuery: (query) => query === "auto" ? "" : query,
    onFocus: loadJavaVersions,
  });
  refreshJavaSuggestions = () => {
    if (document.activeElement === input) renderSuggestions();
  };
}

function showBuildDialog(index = null) {
  loadMinecraftVersions();
  let dialog = $("#build-dialog");
  if (!dialog) {
    dialog = document.createElement("dialog");
    dialog.id = "build-dialog";
    dialog.innerHTML = `
      <form method="dialog" class="build-form">
        <h2>New build</h2>
        <label>Name<input name="name" required maxlength="48"></label>
        <div class="build-select-row"><span>Minecraft version</span><select name="version" aria-label="Minecraft version" required><option value="1.21.4">1.21.4</option></select></div>
        <div class="build-select-row"><span>Loader</span><select name="loader" aria-label="Loader"><option value="Vanilla">Vanilla</option><option value="Fabric">Fabric</option><option value="Quilt">Quilt</option><option value="Forge">Forge</option></select></div>
        <label class="cover-file-label">Cover image (PNG or JPG)<input name="cover_image" type="file" accept="image/png,image/jpeg,.png,.jpg,.jpeg"><span class="cover-help">PNG or JPG, max 2 MB, up to 4096 × 4096 px</span></label>
        <div class="cover-preview-box">
          <img id="build-cover-preview" alt="Build cover preview" hidden>
          <span id="build-cover-empty">No cover selected</span>
        </div>
        <div class="cover-position-controls">
          <label class="cover-position-control">Horizontal <span id="cover-position-x-value">50%</span><input id="cover-position-x" type="range" min="0" max="100" step="1" value="50"></label>
          <label class="cover-position-control">Vertical <span id="cover-position-y-value">50%</span><input id="cover-position-y" type="range" min="0" max="100" step="1" value="50"></label>
        </div>
        <label class="cover-position-control cover-zoom-control">Size <span id="cover-zoom-value">100%</span><input id="cover-zoom" type="range" min="50" max="200" step="1" value="100"></label>
        <div class="cover-actions">
          <button class="mini" id="remove-build-cover" type="button" disabled>Remove image</button>
          <span id="build-cover-status" role="status" aria-live="polite"></span>
        </div>
        <div class="acts"><button class="mini" value="cancel">Cancel</button><button class="mini hot" value="create">Create</button></div>
      </form>`;
    $(".app").append(dialog);
    attachVersionSuggestions(dialog);
    enhanceStyledSelect(dialog.querySelector('select[name="version"]'));
    enhanceStyledSelect(dialog.querySelector('select[name="loader"]'));
    const coverInput = dialog.querySelector('input[name="cover_image"]');
    const coverStatus = dialog.querySelector("#build-cover-status");
    coverInput.addEventListener("change", () => {
      const file = coverInput.files?.[0];
      if (!file) return;
      const sequence = ++coverReadSequence;
      coverImageError = "";
      coverStatus.textContent = "Reading image...";
      coverImageReadTask = readPngCover(file)
        .then((coverImage) => {
          if (sequence !== coverReadSequence) return;
          editingBuildCoverImage = coverImage;
          coverStatus.textContent = "";
          updateCoverPreview(
            dialog,
            coverImage,
            editingBuildCoverPositionX,
            editingBuildCoverPositionY,
            editingBuildCoverZoom,
          );
        })
        .catch((error) => {
          if (sequence !== coverReadSequence) return;
          coverImageError = String(error);
          coverStatus.textContent = coverImageError;
          coverInput.value = "";
        });
    });
    dialog.querySelector("#remove-build-cover").addEventListener("click", () => {
      coverReadSequence += 1;
      coverImageReadTask = Promise.resolve();
      coverImageError = "";
      editingBuildCoverImage = null;
      coverInput.value = "";
      coverStatus.textContent = "";
      editingBuildCoverPositionX = 50;
      editingBuildCoverPositionY = 50;
      editingBuildCoverZoom = 100;
      dialog.querySelector("#cover-position-x").value = "50";
      dialog.querySelector("#cover-position-y").value = "50";
      dialog.querySelector("#cover-zoom").value = "100";
      dialog.querySelector("#cover-position-x-value").textContent = "50%";
      dialog.querySelector("#cover-position-y-value").textContent = "50%";
      dialog.querySelector("#cover-zoom-value").textContent = "100%";
      updateCoverPreview(dialog, null, 50, 50, 100);
    });
    for (const axis of ["x", "y"]) {
      const control = dialog.querySelector(`#cover-position-${axis}`);
      const value = dialog.querySelector(`#cover-position-${axis}-value`);
      control.addEventListener("input", () => {
        const position = Number(control.value);
        value.textContent = `${position}%`;
        if (axis === "x") editingBuildCoverPositionX = position;
        else editingBuildCoverPositionY = position;
        updateCoverPreview(
          dialog,
          editingBuildCoverImage,
          editingBuildCoverPositionX,
          editingBuildCoverPositionY,
          editingBuildCoverZoom,
        );
      });
    }
    const zoomControl = dialog.querySelector("#cover-zoom");
    zoomControl.addEventListener("input", () => {
      editingBuildCoverZoom = Number(zoomControl.value);
      dialog.querySelector("#cover-zoom-value").textContent = `${editingBuildCoverZoom}%`;
      updateCoverPreview(
        dialog,
        editingBuildCoverImage,
        editingBuildCoverPositionX,
        editingBuildCoverPositionY,
        editingBuildCoverZoom,
      );
    });
    dialog.querySelector("form").addEventListener("submit", async (event) => {
      if (event.submitter?.value !== "create") return;
      event.preventDefault();
      await coverImageReadTask;
      if (coverImageError) return;
      const form = new FormData(event.currentTarget);
      const name = String(form.get("name")).trim();
      const version = String(form.get("version")).trim();
      const loader = String(form.get("loader") ?? "");
      if (!name || !version) return;
      const nameTaken = settings.builds.some((build, buildIndex) =>
        buildIndex !== editingBuildIndex
        && build.name.trim().toLocaleLowerCase() === name.toLocaleLowerCase());
      if (nameTaken) {
        setStatus("Build names must be unique.", null, true);
        return;
      }
      if (!supportedLoaders.has(loader)) {
        setStatus("Choose a supported loader before saving.", null, true);
        return;
      }
      const build = {
        name,
        version,
        loader,
        cover_image: editingBuildCoverImage,
        cover_position_x: editingBuildCoverPositionX,
        cover_position_y: editingBuildCoverPositionY,
        cover_zoom: editingBuildCoverZoom,
        loader_version: editingBuildIndex !== null
          && settings.builds[editingBuildIndex].version === version
          && settings.builds[editingBuildIndex].loader === loader
          ? settings.builds[editingBuildIndex].loader_version ?? null
          : null,
        ram_mb: editingBuildIndex === null
          ? settings.default_ram_mb
          : settings.builds[editingBuildIndex].ram_mb,
        playtime_secs: editingBuildIndex === null
          ? 0
          : settings.builds[editingBuildIndex].playtime_secs,
      };
      if (editingBuildIndex === null) {
        settings.builds.push(build);
        settings.selected = settings.builds.length - 1;
      } else {
        settings.builds[editingBuildIndex] = build;
        settings.selected = editingBuildIndex;
      }
      try {
        await saveSettings();
        dialog.close();
        editingBuildIndex = null;
        await render();
      } catch (error) {
        setStatus(`Failed to save build: ${error}`, null, true);
      }
    });
  }
  editingBuildIndex = index;
  coverReadSequence += 1;
  coverImageReadTask = Promise.resolve();
  coverImageError = "";
  editingBuildCoverImage = index === null ? null : settings.builds[index].cover_image ?? null;
  editingBuildCoverPositionX = index === null
    ? 50
    : Math.min(100, Math.max(0, Number(settings.builds[index].cover_position_x ?? 50)));
  editingBuildCoverPositionY = index === null
    ? 50
    : Math.min(100, Math.max(0, Number(settings.builds[index].cover_position_y ?? 50)));
  editingBuildCoverZoom = index === null
    ? 100
    : Math.min(200, Math.max(50, Number(settings.builds[index].cover_zoom ?? 100)));
  const form = dialog.querySelector("form");
  form.elements.cover_image.value = "";
  dialog.querySelector("#build-cover-status").textContent = "";
  form.querySelector("#cover-position-x").value = String(editingBuildCoverPositionX);
  form.querySelector("#cover-position-y").value = String(editingBuildCoverPositionY);
  form.querySelector("#cover-zoom").value = String(editingBuildCoverZoom);
  form.querySelector("#cover-position-x-value").textContent = `${editingBuildCoverPositionX}%`;
  form.querySelector("#cover-position-y-value").textContent = `${editingBuildCoverPositionY}%`;
  form.querySelector("#cover-zoom-value").textContent = `${editingBuildCoverZoom}%`;
  updateCoverPreview(
    dialog,
    editingBuildCoverImage,
    editingBuildCoverPositionX,
    editingBuildCoverPositionY,
    editingBuildCoverZoom,
  );
  form.querySelector("h2").textContent = index === null ? "New build" : "Edit build";
  form.elements.name.value = index === null
    ? `Build ${settings.builds.length + 1}`
    : settings.builds[index].name;
  const selectedVersion = index === null ? "1.21.4" : settings.builds[index].version;
  const versionSelect = form.elements.version;
  if (![...versionSelect.options].some((option) => option.value === selectedVersion)) {
    versionSelect.add(new Option(selectedVersion, selectedVersion));
  }
  versionSelect.value = selectedVersion;
  refreshVersionSuggestions?.();
  versionSelect.value = selectedVersion;
  syncStyledSelect(versionSelect);
  const loaderSelect = form.elements.loader;
  loaderSelect.querySelector('[data-unsupported-loader="true"]')?.remove();
  const selectedLoader = index === null ? "Fabric" : settings.builds[index].loader;
  if (!supportedLoaders.has(selectedLoader)) {
    const option = new Option(`${selectedLoader} (unsupported)`, selectedLoader);
    option.dataset.unsupportedLoader = "true";
    loaderSelect.append(option);
  }
  loaderSelect.value = selectedLoader;
  syncStyledSelect(loaderSelect);
  dialog.showModal();
}

async function renderInstalled() {
  const list = $("#list");
  const empty = $("#empty");
  if (!list || !empty) return;
  const build = currentBuild();
  list.replaceChildren(empty);
  if (!build) {
    empty.hidden = false;
    empty.textContent = "Create a build first.";
    return;
  }
  empty.textContent = "Loading installed content...";
  empty.hidden = false;
  try {
    const items = await invoke("list_installed_content", { build });
    list.replaceChildren(empty);
    empty.hidden = items.length > 0;
    empty.textContent = "Nothing installed through Browse yet.";
    for (const item of items) {
      const row = document.createElement("article");
      row.className = "row";
      row.dataset.cat = "installed";
      const icon = document.createElement("div");
      icon.className = "ico";
      const details = document.createElement("div");
      details.className = "txt";
      const title = document.createElement("h3");
      title.textContent = item.title;
      const file = document.createElement("span");
      file.textContent = `${item.dir}/${item.filename}`;
      details.append(title, file);
      const remove = document.createElement("button");
      remove.className = "inst";
      remove.textContent = "Remove";
      remove.addEventListener("click", async () => {
        remove.disabled = true;
        try {
          await invoke("remove_installed_content", {
            build,
            projectId: item.project_id,
          });
          await renderInstalled();
          await refreshLibrary();
        } catch (error) {
          remove.disabled = false;
          setStatus(`Failed to remove content: ${error}`, null, true);
        }
      });
      row.append(icon, details, remove);
      list.append(row);
    }
  } catch (error) {
    empty.hidden = false;
    empty.textContent = `Failed to load installed content: ${error}`;
  }
}

function renderHits(hits) {
  const list = $("#list");
  const empty = $("#empty");
  if (!list || !empty) return;
  list.replaceChildren(empty);
  empty.hidden = hits.length > 0;
  empty.textContent = "Nothing found.";

  for (const hit of hits) {
    const row = document.createElement("article");
    row.className = "row";
    row.dataset.cat = category;
    const icon = document.createElement("div");
    icon.className = "ico";
    if (hit.icon_url) {
      const image = document.createElement("img");
      image.src = hit.icon_url;
      image.alt = "";
      image.loading = "lazy";
      image.className = "project-icon";
      icon.append(image);
    }
    const details = document.createElement("div");
    details.className = "txt";
    const title = document.createElement("h3");
    title.textContent = hit.title ?? "Unknown project";
    const author = document.createElement("span");
    author.textContent = `by ${hit.author ?? "unknown"}`;
    const description = document.createElement("p");
    description.textContent = hit.description ?? "";
    details.append(title, author, description);
    const downloads = document.createElement("div");
    downloads.className = "dl";
    downloads.textContent = `↓ ${new Intl.NumberFormat().format(hit.downloads ?? 0)}`;
    const install = document.createElement("button");
    install.className = "inst";
    install.textContent = "Install";
    const build = currentBuild();
    install.disabled = installBusy
      || (category === "mods" && (!build || !modLoaders.has(build.loader)));
    install.title = install.disabled && category === "mods"
      ? "Select a mod-loader build first"
      : "";
    install.addEventListener("click", () => installHit(hit, install));
    row.append(icon, details, downloads, install);
    list.append(row);
  }
}

async function searchContent() {
  if (category === "installed") {
    await renderInstalled();
    return;
  }
  const sequence = ++searchSequence;
  const list = $("#list");
  const empty = $("#empty");
  if (!list || !empty) return;
  list.replaceChildren(empty);
  empty.hidden = false;
  empty.textContent = "Searching Modrinth...";

  try {
    const build = currentBuild();
    const hits = await invoke("search_modrinth", {
      query: $("#q")?.value ?? "",
      kind: categories[category],
      version: category === "modpacks" ? null : build?.version ?? null,
      loader: category === "mods" ? build?.loader ?? null : null,
    });
    if (sequence === searchSequence) renderHits(hits);
  } catch (error) {
    if (sequence === searchSequence) {
      empty.hidden = false;
      empty.textContent = `Search failed: ${error}`;
    }
  }
}

async function installHit(hit, button) {
  if (installBusy) return;
  const build = currentBuild();
  const projectId = hit.project_id ?? hit.id;
  if (!projectId) {
    setStatus("Modrinth did not return a project ID.", null, true);
    return;
  }
  installBusy = true;
  button.disabled = true;
  setStatus(`Installing ${hit.title}...`, 0);
  try {
    if (category === "modpacks") {
      await invoke("install_modrinth_modpack", {
        projectId,
        title: hit.title,
      });
      settings = await invoke("load_settings");
      await render();
      setStatus(`Created build: ${hit.title}`, 1);
    } else {
      if (!build) throw new Error("Create or select a build first.");
      const kind = categories[category];
      const count = await invoke("install_modrinth_content", {
        build,
        projectId,
        title: hit.title,
        kind,
      });
      setStatus(`Installed ${hit.title} (${count} file${count === 1 ? "" : "s"})`, 1);
      await refreshLibrary();
      if (category === "installed") await renderInstalled();
    }
  } catch (error) {
    setStatus(`Install failed: ${error}`, null, true);
  } finally {
    installBusy = false;
    await searchContent();
  }
}

async function refreshLibrary({ includeDetails = true } = {}) {
  const build = currentBuild();
  if (!build) return;
  const [mods, installed] = await Promise.all([
    invoke("list_instance_files", { build, kind: "mods" }),
    invoke("list_installed_content", { build }),
  ]);
  const stat = $$("#play .stat b")[1];
  if (stat) stat.textContent = String(mods.filter((name) => name.toLowerCase().endsWith(".jar")).length);
  const modList = $("#modlist");
  if (modList) {
    modList.replaceChildren();
    for (const item of installed.filter((item) => item.dir === "mods")) {
      const row = document.createElement("article");
      row.className = "row";
      const details = document.createElement("div");
      details.className = "txt";
      const title = document.createElement("h3");
      title.textContent = item.title;
      const file = document.createElement("span");
      file.textContent = item.filename;
      details.append(title, file);
      const remove = document.createElement("button");
      remove.className = "x";
      remove.textContent = "✕";
      remove.setAttribute("aria-label", `Remove ${item.title}`);
      remove.addEventListener("click", async () => {
        try {
          await invoke("remove_installed_content", {
            build,
            projectId: item.project_id,
          });
          await refreshLibrary();
          if (category === "installed") await renderInstalled();
        } catch (error) {
          setStatus(`Failed to remove mod: ${error}`, null, true);
        }
      });
      row.append(details, remove);
      modList.append(row);
    }
    if (!modList.children.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = "No mods installed through Browse.";
      modList.append(empty);
    }
  }

  if (!includeDetails) return;
  const [packNames, worldNames] = await Promise.all([
    invoke("list_instance_files", { build, kind: "resourcepacks" }),
    invoke("list_instance_files", { build, kind: "worlds" }),
  ]);
  const packs = $("#packs");
  if (packs) {
    packs.replaceChildren();
    for (const name of packNames) {
      const card = document.createElement("article");
      card.className = "card";
      const title = document.createElement("h3");
      title.textContent = name;
      card.append(title);
      packs.append(card);
    }
    if (!packs.children.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = "No resource packs found.";
      packs.append(empty);
    }
  }
  const worlds = $('[data-p="worlds"]');
  if (worlds) {
    worlds.replaceChildren();
    for (const name of worldNames) {
      const card = document.createElement("article");
      card.className = "card";
      const title = document.createElement("h3");
      title.textContent = name;
      card.append(title);
      worlds.append(card);
    }
    if (!worlds.children.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = "No worlds found.";
      worlds.append(empty);
    }
  }
}

function updateSettingsForm() {
  normalizeAccountSettings();
  updatePlayerSkin(settings.username);
  $("#mem").value = settings.default_ram_mb;
  $("#memv").textContent = `${(settings.default_ram_mb / 1024).toFixed(1)} GB`;
  $("#gameDirectory").value = settings.game_directory;
  $("#javaPath").value = settings.java_path;
  $("#jvmArgs").value = settings.jvm_args ?? "";
  updateAccountForm();
  $("#closeSw").checked = settings.close_on_launch;
  $("#disableAnimations").checked = settings.disable_animations;
  applyMotionPreference(settings.disable_animations);
  $("#sparkSw").checked = settings.spark_particles;
  $("#fullscreenSw").checked = settings.fullscreen;
  $("#windowWidth").value = settings.window_width;
  $("#windowHeight").value = settings.window_height;
  $("#themeSelect").value = settings.theme;
  syncStyledSelect($("#themeSelect"));
  applyTheme(settings.theme);
  window.__setEmberLanguage(settings.language);
  $("#langs .tab.on")?.classList.remove("on");
  $(`#langs [data-lang="${CSS.escape(settings.language)}"]`)?.classList.add("on");
}

async function render() {
  if (!settings.builds.length) {
    settings.builds.push({
      name: "Main",
      version: "1.21.4",
      loader: "Fabric",
      loader_version: null,
      cover_image: null,
      cover_position_x: 50,
      cover_position_y: 50,
      cover_zoom: 100,
      ram_mb: settings.default_ram_mb,
      playtime_secs: 0,
    });
    settings.selected = 0;
    await saveSettings();
  }
  settings.selected = Math.min(settings.selected, settings.builds.length - 1);
  updateSettingsForm();
  updateBuildSummary();
  void refreshLibrary({ includeDetails: false }).catch(showError);
  if (category === "installed") void renderInstalled();
}

function attachHandlers() {
  attachJavaSuggestions();
  enhanceStyledSelect($("#themeSelect"));
  const accountMenu = $("#accountMenu");
  const accountMenuToggle = $("#accountMenuToggle");
  const setAccountMenuOpen = (open) => {
    accountMenu.hidden = !open;
    accountMenuToggle.setAttribute("aria-expanded", String(open));
  };
  accountMenuToggle.addEventListener("click", () => {
    setAccountMenuOpen(accountMenu.hidden);
  });
  document.addEventListener("pointerdown", (event) => {
    if (!$("#accountSwitcher").contains(event.target)) setAccountMenuOpen(false);
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !accountMenu.hidden) {
      setAccountMenuOpen(false);
      accountMenuToggle.focus();
    }
  });
  $("#accountList").addEventListener("click", async (event) => {
    if (accountBusy) return;
    const account = event.target.closest("[data-account-index]");
    if (!account) return;
    const index = Number(account.dataset.accountIndex);
    if (!Number.isInteger(index) || !settings.accounts[index]) return;
    if (index === settings.selected_account) {
      setAccountMenuOpen(false);
      return;
    }
    const previous = accountSnapshot();
    settings.selected_account = index;
    settings.username = settings.accounts[index];
    setAccountStatus("");
    if (await persistAccountChanges(previous)) setAccountMenuOpen(false);
  });
  $("#addAccount").addEventListener("click", async () => {
    if (accountBusy) return;
    const name = $("#newAccountName").value.trim();
    if (!/^[A-Za-z0-9_]{3,16}$/.test(name)) {
      setAccountStatus("Use 3-16 letters, numbers, or underscores.", true);
      return;
    }
    const existingIndex = settings.accounts.findIndex((account) => account.toLowerCase() === name.toLowerCase());
    if (existingIndex >= 0) {
      const previous = accountSnapshot();
      settings.selected_account = existingIndex;
      settings.username = settings.accounts[existingIndex];
      $("#newAccountName").value = "";
      updateAccountForm();
      if (await persistAccountChanges(previous)) setAccountStatus("Account already exists; selected.");
      return;
    }
    const previous = accountSnapshot();
    settings.accounts.push(name);
    settings.selected_account = settings.accounts.length - 1;
    settings.username = name;
    $("#newAccountName").value = "";
    updateAccountForm();
    if (await persistAccountChanges(previous)) setAccountStatus("Account added.");
    else $("#newAccountName").value = name;
  });
  $("#newAccountName").addEventListener("keydown", (event) => {
    if (event.key === "Enter") $("#addAccount").click();
  });
  $("#removeAccount").addEventListener("click", async () => {
    if (accountBusy) return;
    if (settings.accounts.length <= 1) {
      setAccountStatus("At least one account must remain.", true);
      return;
    }
    const previous = accountSnapshot();
    settings.accounts.splice(settings.selected_account, 1);
    settings.selected_account = Math.min(settings.selected_account, settings.accounts.length - 1);
    settings.username = settings.accounts[settings.selected_account];
    updateAccountForm();
    if (await persistAccountChanges(previous)) setAccountStatus("Account removed.");
  });
  const supportSpoiler = $("#support-spoiler");
  supportSpoiler.addEventListener("pointerenter", (event) => {
    if (event.pointerType !== "touch") supportSpoiler.open = true;
  });
  supportSpoiler.addEventListener("pointerleave", (event) => {
    if (event.pointerType !== "touch" && !supportSpoiler.contains(document.activeElement)) {
      supportSpoiler.open = false;
    }
  });
  supportSpoiler.addEventListener("focusin", () => {
    supportSpoiler.open = true;
  });
  supportSpoiler.addEventListener("focusout", (event) => {
    if (!supportSpoiler.contains(event.relatedTarget) && !supportSpoiler.matches(":hover")) {
      supportSpoiler.open = false;
    }
  });
  $("#support-link").addEventListener("click", async (event) => {
    event.preventDefault();
    try {
      await invoke("open_support_link");
    } catch (error) {
      setStatus(`Failed to open support link: ${error}`, null, true);
    }
  });
  $("#copy-support").addEventListener("click", async (event) => {
    try {
      const link = $("#support-link").href;
      try {
        await navigator.clipboard.writeText(link);
      } catch {
        const fallback = document.createElement("textarea");
        fallback.value = link;
        fallback.style.position = "fixed";
        fallback.style.opacity = "0";
        $(".app").append(fallback);
        let copied = false;
        try {
          fallback.select();
          copied = document.execCommand("copy");
        } finally {
          fallback.remove();
        }
        if (!copied) throw new Error("Clipboard access was denied");
      }
      event.currentTarget.textContent = "Copied ✓";
    } catch (error) {
      setStatus(`Failed to copy support link: ${error}`, null, true);
    }
  });
  $("#play .play").addEventListener("click", async () => {
    if (launchBusy) return;
    const build = currentBuild();
    if (!build) {
      setStatus("Create a build first.", null, true);
      return;
    }
    launchBusy = true;
    $("#play .play").disabled = true;
    setStatus("Preparing game...", 0);
    let started = false;
    try {
      await invoke("launch_game", {
        build,
        username: settings.username,
        javaOverride: settings.java_path,
        jvmArgs: settings.jvm_args ?? "",
        windowWidth: settings.window_width,
        windowHeight: settings.window_height,
        fullscreen: settings.fullscreen,
      });
      started = true;
      if (settings.close_on_launch) {
        try {
          await window.__TAURI__.window.getCurrentWindow().close();
        } catch (error) {
          appendLog(`Failed to close launcher: ${error}`);
        }
      }
    } catch (error) {
      setStatus(`Launch failed: ${error}`, null, true);
      appendLog(`Launch failed: ${error}`);
    } finally {
      if (!started) {
        launchBusy = false;
        $("#play .play").disabled = false;
      }
    }
  });

  $("#build-prev").addEventListener("click", () => setSelected(settings.selected - 1));
  $("#build-next").addEventListener("click", () => setSelected(settings.selected + 1));
  $("#build-add").addEventListener("click", () => showBuildDialog());
  $("#open-instance").addEventListener("click", async () => {
    const build = currentBuild();
    if (!build) return;
    const tab = $("#libtabs .tab.on")?.dataset.t ?? "instances";
    const folder = { instances: "instance", mods: "mods", packs: "resourcepacks", worlds: "worlds" }[tab];
    try {
      await invoke("open_instance_folder", { build, kind: folder });
    } catch (error) {
      setStatus(`Failed to open folder: ${error}`, null, true);
    }
  });

  $("#libtabs").addEventListener("click", (event) => {
    if (event.target.closest('[data-t="mods"]')) refreshLibrary().catch(showError);
    if (event.target.closest('[data-t="packs"]')) refreshLibrary().catch(showError);
    if (event.target.closest('[data-t="worlds"]')) refreshLibrary().catch(showError);
  });

  $("#cats").addEventListener("click", (event) => {
    const tab = event.target.closest("[data-c]");
    if (!tab) return;
    category = tab.dataset.c;
    clearTimeout(searchTimer);
    searchContent();
  });
  $("#q").addEventListener("input", () => {
    if (category === "installed") return;
    clearTimeout(searchTimer);
    searchTimer = setTimeout(searchContent, 350);
  });
  $("#addmod").addEventListener("click", () => {
    $('nav [data-v="browse"]').click();
    $("#cats [data-c='mods']").click();
  });

  $("#chooseGameDirectory").addEventListener("click", async (event) => {
    const button = event.currentTarget;
    button.disabled = true;
    try {
      const directory = await invoke("choose_game_directory", {
        currentPath: $("#gameDirectory").value,
      });
      if (directory) $("#gameDirectory").value = directory;
    } catch (error) {
      setStatus(`Failed to choose game data folder: ${error}`, null, true);
    } finally {
      button.disabled = false;
    }
  });

  $("#mem").addEventListener("input", (event) => {
    const value = Number(event.target.value);
    $("#memv").textContent = `${(value / 1024).toFixed(1)} GB`;
  });
  $("#save").addEventListener("click", async (event) => {
    const saveButton = event.currentTarget;
    clearTimeout(saveFeedbackTimer);
    saveButton.disabled = true;
    saveButton.textContent = "Saving...";
    settings.default_ram_mb = Number($("#mem").value);
    settings.game_directory = $("#gameDirectory").value.trim();
    settings.java_path = $("#javaPath").value.trim() || "auto";
    settings.jvm_args = $("#jvmArgs").value.trim();
    settings.close_on_launch = $("#closeSw").checked;
    settings.disable_animations = $("#disableAnimations").checked;
    settings.spark_particles = $("#sparkSw").checked;
    settings.fullscreen = $("#fullscreenSw").checked;
    settings.window_width = Math.max(640, Math.min(7680, Number($("#windowWidth").value) || 1280));
    settings.window_height = Math.max(360, Math.min(4320, Number($("#windowHeight").value) || 720));
    const build = currentBuild();
    if (build) build.ram_mb = settings.default_ram_mb;
    try {
      await saveSettings();
      saveButton.textContent = "Saved ✓";
      await render();
      saveFeedbackTimer = setTimeout(() => {
        saveButton.textContent = "Save";
        saveFeedbackTimer = undefined;
      }, 1800);
    } catch (error) {
      saveButton.textContent = "Save";
      setStatus(`Failed to save settings: ${error}`, null, true);
    } finally {
      saveButton.disabled = false;
    }
  });

  $("#langs").addEventListener("click", (event) => {
    const tab = event.target.closest("[data-lang]");
    if (!tab) return;
    settings.language = tab.dataset.lang;
    saveSettings().catch((error) => setStatus(`Failed to save language: ${error}`, null, true));
  });
  $("#themeSelect").addEventListener("change", (event) => {
    settings.theme = event.target.value;
    applyTheme(settings.theme);
    saveSettings().catch((error) => setStatus(`Failed to save theme: ${error}`, null, true));
  });
  $("#disableAnimations").addEventListener("change", (event) => {
    settings.disable_animations = event.currentTarget.checked;
    applyMotionPreference(settings.disable_animations);
    saveSettings().catch((error) => setStatus(`Failed to save settings: ${error}`, null, true));
  });
  $("#clear").addEventListener("click", () => $("#term").replaceChildren());
  $("#copy").addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText($("#term").innerText);
    } catch (error) {
      setStatus(`Failed to copy logs: ${error}`, null, true);
    }
  });
}

function showError(error) {
  setStatus(String(error), null, true);
}

async function syncWindowLayout() {
  const appWindow = window.__TAURI__.window.getCurrentWindow();
  const [maximized, fullscreen] = await Promise.all([
    appWindow.isMaximized(),
    appWindow.isFullscreen(),
  ]);
  document.body.classList.toggle("window-expanded", maximized || fullscreen);
}

async function init() {
  try {
    settings = await invoke("load_settings");
    $("#term").replaceChildren();
    attachHandlers();
    await render();
    await Promise.all([
      listen("launch-progress", ({ payload }) => {
        const [message, progress] = payload;
        setStatus(message, progress);
      }),
      listen("install-progress", ({ payload }) => {
        setStatus(payload);
      }),
      listen("game-log", ({ payload }) => appendLog(payload)),
      listen("game-exit", async ({ payload }) => {
        launchBusy = false;
        $("#play .play").disabled = false;
        setStatus(`Game closed: ${payload}`, 1);
        try {
          settings = await invoke("load_settings");
          await render();
        } catch (error) {
          showError(error);
        }
      }),
    ]);

    const appWindow = window.__TAURI__.window.getCurrentWindow();
    void syncWindowLayout().catch((error) => appendLog(`Failed to update window layout: ${error}`));
    void appWindow.onResized(() => {
      void syncWindowLayout().catch((error) => appendLog(`Failed to update window layout: ${error}`));
    }).catch((error) => appendLog(`Failed to listen for window resizing: ${error}`));

    void refreshLibrary({ includeDetails: false }).catch(showError);
    $('nav [data-v="browse"]').addEventListener("click", () => searchContent().catch(showError));
    $('nav [data-v="library"]').addEventListener("click", () => refreshLibrary().catch(showError));
  } catch (error) {
    setStatus(`Launcher initialization failed: ${error}`, null, true);
    appendLog(`Launcher initialization failed: ${error}`);
  } finally {
    await dismissStartupSplash();
  }
}

document.addEventListener("DOMContentLoaded", init, { once: true });
