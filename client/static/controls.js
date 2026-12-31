// Keep option values and form state in the select. Use the same popup for
// discovery, backup positions, saved sources and event filters.
if (HTMLElement.prototype.showPopover) customElements.define("wnc-picker", class extends HTMLElement {
  connectedCallback() {
    const select = this.querySelector("select");
    const trigger = document.createElement("button");
    trigger.type = "button";
    trigger.className = "pointer choiceTrigger";
    const menu = document.createElement("div");
    menu.popover = "auto";
    menu.className = "choiceMenu";
    menu.id = select.id + "Options";
    menu.setAttribute("role", "listbox");
    const label = select.getAttribute("aria-label") || select.labels[0].textContent;
    menu.setAttribute("aria-label", label);
    trigger.setAttribute("aria-haspopup", "listbox");
    trigger.setAttribute("aria-controls", menu.id);
    trigger.setAttribute("aria-expanded", "false");
    this.append(trigger, menu);
    function showChoice(element, option) {
      element.textContent = option?.text ?? "";
      if (select.id !== "backupPriority" || !option) return;
      const badge = document.createElement("span");
      badge.className = "upsRole " + (option.value ? "backupRole" : "monitorRole");
      badge.textContent = option.text.split(" · ")[0];
      element.replaceChildren(badge, option.text.slice(badge.textContent.length));
    }
    function sync() {
      trigger.disabled = select.disabled;
      showChoice(trigger, select.selectedOptions[0]);
      trigger.setAttribute("aria-label", label + ": " + trigger.textContent);
      if (menu.matches(":popover-open")) menu.hidePopover();
    }
    new MutationObserver(sync).observe(select, {childList:true, attributes:true});
    select.addEventListener("change", sync);
    trigger.id = select.id + "Button";
    for (const item of [...select.labels]) item.htmlFor = trigger.id;
    sync();

    function open() {
      if (select.disabled || !select.options.length) return;
      const rect = trigger.getBoundingClientRect();
      const below = innerHeight - rect.bottom;
      const above = below < 240 && rect.top > below;
      menu.style.minWidth = rect.width + "px";
      menu.style.maxHeight = Math.min(336, (above ? rect.top : below) - 14) + "px";
      menu.style.top = above ? "auto" : rect.bottom + 5 + "px";
      menu.style.bottom = above ? innerHeight - rect.top + 5 + "px" : "auto";
      menu.replaceChildren(...Array.from(select.options, option => {
        const item = document.createElement("div");
        item.tabIndex = -1;
        item.className = "pointer";
        item.setAttribute("role", "option");
        item.setAttribute("aria-selected", option.selected);
        showChoice(item, option);
        item.onclick = () => {
          menu.hidePopover();
          trigger.focus({preventScroll:true});
          if (option.selected) return;
          select.value = option.value;
          select.dispatchEvent(new Event("input", {bubbles:true}));
          select.dispatchEvent(new Event("change", {bubbles:true}));
          sync();
        };
        return item;
      }));
      menu.showPopover();
      window.addEventListener("scroll", close, true);
      window.addEventListener("resize", close);
      menu.style.left = Math.max(8, Math.min(rect.left, innerWidth - menu.offsetWidth - 8)) + "px";
      menu.children[Math.max(0, select.selectedIndex)].focus({preventScroll:true});
      menu.scrollTop = Math.max(0, document.activeElement.offsetTop - menu.clientHeight / 2);
    }
    trigger.popoverTargetElement = menu;
    trigger.onclick = event => {
      event.preventDefault();
      if (menu.matches(":popover-open")) menu.hidePopover();
      else open();
    };
    trigger.onkeydown = event => {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        open();
      }
    };
    menu.onkeydown = event => {
      const items = [...menu.children];
      const index = items.indexOf(document.activeElement);
      const next = {ArrowDown:index + 1, ArrowUp:index - 1, Home:0, End:items.length - 1,
        PageUp:0, PageDown:items.length - 1}[event.key];
      if (next != null) {
        event.preventDefault();
        items[(next + items.length) % items.length].focus();
      } else if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        items[index].click();
      } else if (event.key.length === 1 && !event.ctrlKey && !event.metaKey) {
        event.preventDefault();
        const after = items.slice(index + 1).concat(items.slice(0, index + 1));
        after.find(item => item.textContent.toLowerCase().startsWith(event.key.toLowerCase()))?.focus();
      } else if (event.key === "Tab" || event.key === "Escape") {
        if (event.key === "Escape") event.preventDefault();
        menu.hidePopover();
        trigger.focus();
      }
    };
    function close(event) {
      if (event.target !== menu && menu.matches(":popover-open")) menu.hidePopover();
    }
    menu.ontoggle = () => {
      const shown = menu.matches(":popover-open");
      trigger.setAttribute("aria-expanded", shown);
      if (!shown) {
        window.removeEventListener("scroll", close, true);
        window.removeEventListener("resize", close);
        menu.replaceChildren();
      }
    };
  }
});
