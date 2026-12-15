// This file also runs directly from disk. All examples live in memory.
(() => {
  "use strict"
  const $ = (selector, element = document) => element.querySelector(selector)
  const all = (selector, element = document) => Array.from(element.querySelectorAll(selector))
  const pressed = (button, value) => button.setAttribute("aria-pressed", String(value))
  const reduced = matchMedia("(prefers-reduced-motion: reduce)")
  const search = $("#search")
  const viewer = $("#viewer")
  const query = $("#query")

  // Match the practice sheet in src/desktop/guide.rs. One history entry per
  // change, including the cursor position before it. Browsing doesn't undo.
  const frames = all(".frame")
  const initial = () => frames.map(() => ({ flag: "", stars: 0 }))
  let photos = initial()
  let current = 0
  const history = []
  const tools = all("[data-key]")
  const flagName = { p: "Pick", x: "Reject", "": "" }
  function paintSheet(announce) {
    const picks = []
    frames.forEach((button, i) => {
      const { flag, stars } = photos[i]
      const name = 2101 + i
      if (flag === "p") picks.push(`IMG_${name}.JPG`)
      const rating = stars === 1 ? "1 star" : `${stars} stars`
      const info = `Frame ${name}. ${flagName[flag] || "Unflagged"}. ${rating}.`
      button.dataset.flag = flag
      pressed(button, current === i)
      $(".decision", button).textContent = flagName[flag]
      $(".stars", button).textContent = stars ? `${stars} ${stars === 1 ? "star" : "stars"}` : ""
      button.setAttribute("aria-label", info + " " + $("img", button).alt)
      if (announce && current === i) $("#spoken").textContent = info
    })
    const { flag, stars } = photos[current]
    for (const button of tools) {
      const key = button.dataset.key
      if (Number(key)) {
        pressed(button, stars === +key)
        button.classList.toggle("on", stars >= +key)
      } else if (key === "undo" || key === "reset") {
        button.disabled = !history.length
      } else if (key !== "u") {
        pressed(button, flag === key)
      }
    }
    $("#picked").textContent = !picks.length ? "No picks yet"
      : `${picks.length} ${picks.length === 1 ? "pick" : "picks"} for export`
    $("#delivery").textContent = picks.length ? picks.join(", ") : "Select a frame and press P to add it here."
    const next = $("#next-step")
    next.href = picks.length >= 2 ? "#review--export-the-photos" : "#walkthrough"
    next.firstChild.textContent = picks.length >= 2 ? "Learn to export picks " : "Walk through the shoot "
  }

  function practice(key) {
    if (key === "undo") {
      if (!history.length) return
      const previous = history.pop()
      current = previous.current
      photos = previous.photos
    } else if (key === "reset") {
      current = 0
      photos = initial()
      history.length = 0
    } else if (key === "arrowleft" || key === "arrowright") {
      const delta = key === "arrowleft" ? -1 : 1
      current = Math.max(0, Math.min(current + delta, photos.length - 1))
      if (document.activeElement.matches(".frame")) frames[current].focus()
    } else {
      let { flag, stars } = photos[current]
      if (key === "p" || key === "x") flag = key
      if (key === "u" || key === "r") flag = ""
      if (/^[0-5]$/.test(key)) stars = +key
      if (key === "r") stars = 0
      if (photos[current].flag === flag && photos[current].stars === stars) return
      if (history.length === 64) history.shift()
      history.push({ current, photos: photos.slice() })
      photos[current] = { flag, stars }
    }
    paintSheet(true)
  }
  frames.forEach((button, i) => button.addEventListener("click", () => {
    current = i
    paintSheet(true)
  }))
  for (const button of tools) button.addEventListener("click", () => practice(button.dataset.key))
  paintSheet(false)

  // The same screenshot is reachable from the walkthrough and the reference.
  const reel = $("#reel")
  const captures = all(".capture", reel)
  const left = $("#left")
  const right = $("#right")
  function updateTrack() {
    const end = reel.scrollWidth - reel.clientWidth
    left.disabled = reel.scrollLeft < 1
    right.disabled = reel.scrollLeft >= end - 1
    const part = reel.clientWidth / reel.scrollWidth
    const track = $(".track span")
    track.style.width = `${part * 100}%`
    track.style.transform = `translateX(${reel.scrollLeft / reel.clientWidth * 100}%)`
  }
  function step(direction) {
    const slot = captures[1].offsetLeft - captures[0].offsetLeft
    reel.scrollBy({ left: direction * slot, behavior: reduced.matches ? "instant" : "smooth" })
  }
  reel.addEventListener("keydown", (event) => {
    if (event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) return
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault()
      step(event.key === "ArrowLeft" ? -1 : 1)
    }
  })
  // Touch and trackpad scrolling are native. A mouse drag should advance
  // the strip without following the screenshot link on release.
  let drag = null
  reel.addEventListener("pointerdown", (event) => {
    if (event.pointerType !== "mouse" || event.button !== 0) return
    drag = { x: event.clientX, scroll: reel.scrollLeft, moved: false }
  })
  reel.addEventListener("pointermove", (event) => {
    if (!drag || event.buttons !== 1) return
    const distance = drag.x - event.clientX
    if (!drag.moved && Math.abs(distance) > 6) {
      drag.moved = true
      reel.setPointerCapture(event.pointerId)
      reel.classList.add("moving")
    }
    if (drag.moved) reel.scrollLeft = drag.scroll + distance
  })
  function finishDrag() {
    if (drag?.moved) reel.classList.remove("moving")
    drag = null
  }
  reel.addEventListener("pointerup", finishDrag)
  reel.addEventListener("pointercancel", finishDrag)
  reel.addEventListener("dragstart", (event) => event.preventDefault())
  left.addEventListener("click", () => step(-1))
  right.addEventListener("click", () => step(1))
  reel.addEventListener("scroll", updateTrack, { passive: true })
  window.addEventListener("resize", updateTrack)
  const canvas = $(".canvas")
  const full = $("#full")
  const outline = $(".enlarged span")
  const zoom = $("#zoom")
  const locate = $("#locate")
  let slide = 0
  function positionViewer() {
    const actual = zoom.getAttribute("aria-pressed") === "true"
    canvas.classList.toggle("actual", actual)
    outline.hidden = locate.getAttribute("aria-pressed") === "false"
    const [x, y, w, h] = captures[slide].dataset.target.split(",").map(Number)
    Object.assign(outline.style, {
      left: x / 1344 * 100 + "%", top: y / 840 * 100 + "%",
      width: w / 1344 * 100 + "%", height: h / 840 * 100 + "%",
    })
    canvas.scrollLeft = (x + w / 2) * full.clientWidth / 1344 - canvas.clientWidth / 2
    canvas.scrollTop = (y + h / 2) * full.clientHeight / 840 - canvas.clientHeight / 2
  }
  function showSlide(index) {
    slide = (index + captures.length) % captures.length
    const shot = captures[slide]
    const row = shot.closest("li")
    const link = $("h3 a", row)
    $("#viewer-heading").textContent = `${slide + 1} / ${captures.length} · ${link.textContent}`
    $("#instruction").textContent = $("p", row).textContent
    $("#chapter-link").href = link.getAttribute("href")
    full.src = shot.href
    full.alt = $("img", shot).alt
    if (!viewer.open) viewer.showModal()
    positionViewer()
  }
  $("#older").addEventListener("click", () => showSlide(slide - 1))
  $("#newer").addEventListener("click", () => showSlide(slide + 1))
  for (const button of [locate, zoom]) button.addEventListener("click", () => {
    pressed(button, button.getAttribute("aria-pressed") !== "true")
    positionViewer()
  })
  for (const shot of all("[data-shot]")) {
    shot.setAttribute("aria-haspopup", "dialog")
    shot.addEventListener("click", (event) => {
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
      const index = captures.findIndex((c) => c.dataset.shot === shot.dataset.shot)
      if (index < 0) return
      event.preventDefault()
      pressed(zoom, false)
      pressed(locate, true)
      showSlide(index)
    })
  }
  for (const dialog of [search, viewer]) {
    $("[data-dismiss]", dialog).addEventListener("click", () => dialog.close())
    dialog.addEventListener("click", (event) => {
      if (event.target !== dialog) return
      const rect = dialog.getBoundingClientRect()
      if (event.clientX < rect.left || event.clientX > rect.right ||
          event.clientY < rect.top || event.clientY > rect.bottom) dialog.close()
    })
  }

  // Install tabs stay reachable by direct links, including search results.
  const platforms = all("[data-platform]")
  function switchPlatform(os) {
    for (const b of platforms) pressed(b, b.dataset.platform === os)
    for (const page of all("[data-os]")) page.hidden = page.dataset.os !== os
  }
  for (const b of platforms) b.addEventListener("click", () => switchPlatform(b.dataset.platform))
  switchPlatform(/Mac/.test(navigator.platform) ? "mac" : "fedora")
  function reveal(hash) {
    if (!hash) return
    const target = document.getElementById(hash.slice(1))
    if (!target) return
    if (target.dataset.os) switchPlatform(target.dataset.os)
    const chapter = target.closest("details")
    if (chapter) chapter.open = true
    target.scrollIntoView({ block: "start" })
  }
  window.addEventListener("hashchange", () => reveal(location.hash))
  document.addEventListener("click", (e) => {
    const a = e.target.closest("a[href^='#']")
    if (!a || e.ctrlKey || e.altKey || e.shiftKey || e.metaKey) return
    a.closest("dialog")?.close()
    // Following the current fragment a second time won't fire hashchange.
    if (a.hash === location.hash) reveal(a.hash)
  })

  // Build a small local index before adding copy buttons to code snippets.
  const normalize = (text) => text.toLowerCase().replaceAll("’", "'").replace(/\s+/g, " ").trim()
  const topics = all("[data-topic]").map((element) => {
    const title = element.dataset.topic
    const section = element.closest(".chapter")?.querySelector("summary").textContent
      || (element.closest("#install") ? "Installation" : "Troubleshooting")
    const body = element.textContent.trim().replace(/\s+/g, " ")
    const excerpt = body.startsWith(title) ? body.slice(title.length).trim() : body
    return {
      id: element.id, title, section, excerpt,
      heading: normalize(title),
      body: normalize(`${title} ${excerpt} ${section} ${element.dataset.os || ""}`),
    }
  })
  function results() {
    const terms = normalize(query.value).split(" ").filter(Boolean)
    const matches = topics.filter((row) => terms.every((term) => row.body.includes(term)))
    const score = (row) => terms.filter((term) => row.heading.includes(term)).length
    matches.sort((a, b) => score(b) - score(a))
    const output = $("#results")
    output.replaceChildren()
    $("#result-info").textContent = !matches.length ? "No matches. Try a shorter phrase or a key name."
      : `Showing ${Math.min(10, matches.length)} of ${matches.length} topics. Move with ↓ and open with Enter.`
    for (const row of matches.slice(0, 10)) {
      const link = document.createElement("a")
      link.href = "#" + row.id
      const heading = document.createElement("strong")
      heading.textContent = row.section + " · " + row.title
      const excerpt = document.createElement("span")
      const i = terms.length ? normalize(row.excerpt).indexOf(terms[0]) : 0
      const start = Math.max(0, i - 38)
      const end = start + 138
      excerpt.textContent = (start ? "…" : "") + row.excerpt.slice(start, end) + (end < row.excerpt.length ? "…" : "")
      link.append(heading, excerpt)
      output.append(link)
    }
  }
  function find() {
    search.showModal()
    results()
    query.focus()
    query.select()
  }
  for (const b of all("[data-search]")) b.addEventListener("click", find)
  query.addEventListener("input", results)
  search.addEventListener("keydown", (e) => {
    if (e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return
    if (e.target === query && e.key === "Enter") {
      e.preventDefault()
      $("#results a")?.click()
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault()
      const controls = [query, ...all("#results a")]
      const at = controls.indexOf(e.target) + (e.key === "ArrowUp" ? -1 : 1)
      controls[Math.min(controls.length - 1, Math.max(0, at))].focus()
    }
  })
  for (const pre of all("pre")) {
    const code = $("code", pre)
    if (!code) continue
    const button = document.createElement("button")
    button.textContent = "Copy"
    button.setAttribute("aria-live", "polite")
    pre.append(button)
    let timer
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(code.textContent.trimEnd())
        button.textContent = "Copied"
      } catch {
        const range = document.createRange()
        range.selectNodeContents(code)
        const selected = window.getSelection()
        selected.removeAllRanges()
        selected.addRange(range)
        button.textContent = "Selected"
        try {
          if (document.execCommand("copy")) button.textContent = "Copied"
        } catch { /* the original text is selected for manual copying */ }
      }
      clearTimeout(timer)
      timer = setTimeout(() => { button.textContent = "Copy" }, 2200)
    })
  }

  // The sample job is limited to 30 characters, below the 180-byte limit
  // for components in src/ingest/naming.rs.
  function sanitize(value) {
    const part = value.replace(/[\p{Cc}\p{White_Space}<>:"/\\|?*_-]+/gu, (run) => run[0] === "_" ? "_" : "-")
      .replace(/^[-_. ]+|[-_. ]+$/g, "")
    return /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)/i.test(part) ? "_" + part : part
  }
  function filename() {
    const job = sanitize($("#job").value)
    const name = $("#pattern").value === "original" ? "IMG_2101" : sanitize(job + "-0001")
    $("#example").textContent = job ? `Pictures/${job}/${name}.JPG` : "Enter a job code with a letter or number."
  }
  $("#job").addEventListener("input", filename)
  $("#pattern").addEventListener("change", filename)
  filename()
  function chooseCopy() {
    const flags = $("#flag-b").selectedIndex - $("#flag-a").selectedIndex
    const stars = Number($("#stars-a").value) - Number($("#stars-b").value)
    const copy = (flags || stars) >= 0 ? "Alps" : "Second import"
    const reason = flags ? "Its flag takes priority." : stars ? "It has more stars."
      : "The flags and stars match, so the first path in alphabetical order wins."
    $("#winner").textContent = `Keep the copy in ${copy}. ${reason}`
  }
  for (const select of all(".copy-options select")) select.addEventListener("change", chooseCopy)
  chooseCopy()

  document.addEventListener("keydown", (e) => {
    if (e.defaultPrevented || e.isComposing || e.altKey || search.open) return
    const key = e.key.toLowerCase()
    const primary = e.ctrlKey || e.metaKey
    if (viewer.open) {
      if (e.target === canvas && canvas.classList.contains("actual")) return
      if (!primary && (key === "arrowright" || key === "arrowleft")) {
        e.preventDefault()
        showSlide(slide + (key === "arrowright" ? 1 : -1))
      }
      return
    }
    if (e.target.closest("input,select,textarea,[contenteditable]")) return
    if ((!primary && key === "/") || (primary && key === "k")) {
      e.preventDefault()
      find()
      return
    }
    if (e.target.closest("#reel") || e.shiftKey) return
    const sheet = $(".contact").getBoundingClientRect()
    if (sheet.top >= innerHeight || sheet.bottom < 0) return
    if (primary ? key === "z" : /^(p|x|u|r|[0-5]|arrowright|arrowleft)$/.test(key)) {
      e.preventDefault()
      practice(primary ? "undo" : key)
    }
  })

  let closed = []
  window.addEventListener("beforeprint", () => {
    closed = all("details:not([open])")
    for (const entry of closed) entry.open = true
  })
  window.addEventListener("afterprint", () => {
    for (const entry of closed) entry.open = false
  })
  document.documentElement.classList.add("ready")
  updateTrack()
  reveal(location.hash)
  if (!reduced.matches && "IntersectionObserver" in window) {
    const appear = new IntersectionObserver((entries) => {
      for (const { target, isIntersecting } of entries) {
        if (!isIntersecting) continue
        target.classList.add("in-view")
        appear.unobserve(target)
      }
    })
    for (const part of all(".contact, .section-head, #reel li, .plate, .setup, .book, .questions, .strip")) {
      appear.observe(part)
    }
  }
})()
