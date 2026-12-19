const pages = import.meta.glob("./pages/*.ts", { eager: true });

export const count = Object.keys(pages).length;
