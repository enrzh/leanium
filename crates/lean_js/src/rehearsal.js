// What nearly all pages with scripts do, played once while a startup snapshot
// is made, see `rehearse` in snapshot.rs. Only which functions of the prelude
// it calls matters: their bytecode becomes a part of the snapshot, and so of
// the heap of every page. Nothing belongs here that only some pages use, and
// no first use of a `section`, whose maker is large and runs only once.
{
  const heard = (e) => { e.preventDefault(); };
  const main = document.createElement('div');
  main.addEventListener('click', heard, false);
  main.addEventListener('click', heard, { once: true });
  main.onclick = heard;
  main.append(document.createElement('span'), 'text');
  document.body.append(main);
  main.firstChild.dispatchEvent(new Event('click', { bubbles: true, cancelable: true }));
  main.removeEventListener('click', heard, false);
  addEventListener('load', heard);
  document.addEventListener('DOMContentLoaded', heard);
  main.id = 'main';
  main.innerHTML = '<b>x</b>';
  main.remove();
  setTimeout(() => {}, 0);
  requestAnimationFrame(() => {});
}
true;
