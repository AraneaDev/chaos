export function mountCounter(host: HTMLElement, start = 0): void {
  let count = start;
  const button = document.createElement("button");
  const render = () => {
    button.textContent = `Clicked ${count} times`;
    button.disabled = count >= 3;
  };
  button.addEventListener("click", () => {
    count += 1;
    render();
  });
  render();
  host.append(button);
}
