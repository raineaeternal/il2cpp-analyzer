FROM node:22-bookworm-slim
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci
COPY import.js ./
ENTRYPOINT ["node", "import.js"]
