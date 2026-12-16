const host = 'org.nova.rust.download';
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: 'send', title: 'Download with Nova', contexts: ['link'],
      targetUrlPatterns: ['https://*/*','http://*/*']
    });
  });
});
function status(ok) {
  chrome.action.setBadgeBackgroundColor({color: ok ? '#257455' : '#b73142'});
  chrome.action.setBadgeText({text: ok ? 'OK' : '!'});
  chrome.action.setTitle({title: ok ? 'Queued in Nova.' : 'Canceled or unavailable. Check the Nova browser connector.'});
}
chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (tab && tab.incognito) return;
  if (info.menuItemId !== 'send' || !info.linkUrl) return;
  chrome.runtime.sendNativeMessage(host, {url: info.linkUrl}, reply => {
    status(!chrome.runtime.lastError && !!reply && reply.ok);
  });
});

// One click on the toolbar toggles automatic handling on this browser.
function indicate(enabled) {
  chrome.action.setBadgeBackgroundColor({color:'#2761bc'});
  chrome.action.setBadgeText({text:enabled ? 'ON' : ''});
  chrome.action.setTitle({title:enabled ? 'Nova automatic downloads on. Click to disable.' : 'Click to enable Nova for direct downloads.'});
}
chrome.storage.local.get('automatic', s => indicate(!!s.automatic));
chrome.action.onClicked.addListener(() => {
  chrome.storage.local.get('automatic', s => {
    chrome.storage.local.set({automatic:!s.automatic}, () => indicate(!s.automatic));
  });
});
chrome.downloads.onCreated.addListener(item => {
  if (item.incognito || item.byExtensionId || item.paused || item.state !== 'in_progress' ||
      item.danger !== 'safe') return;
  let link;
  try { link = new URL(item.url); } catch { return; }
  if (link.protocol !== 'https:' || link.username || link.password || link.search ||
      !/\.(pdf|jpe?g|png|webp|gif|mp4|mp3|wav|flac|mkv|webm|zip|7z|rar|tar|gz)$/i.test(link.pathname)) return;
  chrome.storage.local.get('automatic', s => {
    if (!s.automatic) return;
    chrome.downloads.pause(item.id, () => {
      if (chrome.runtime.lastError) return;
      const resume = () => chrome.downloads.resume(item.id, () => { void chrome.runtime.lastError; });
      chrome.downloads.search({id:item.id}, items => {
        if (chrome.runtime.lastError || !items || !items[0] || !items[0].paused ||
            items[0].danger !== 'safe' || items[0].state !== 'in_progress') return resume();
        chrome.runtime.sendNativeMessage(host, {url:item.url, automatic:true}, response => {
          if (chrome.runtime.lastError || !response || !response.ok) return resume();
          chrome.downloads.cancel(item.id, () => { void chrome.runtime.lastError; });
        });
      });
    });
  });
});
