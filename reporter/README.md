# API de relatos do Janjinha

Este Worker recebe o relatório do aplicativo e cria uma issue no GitHub. Assim, quem usa o
Janjinha não precisa de uma conta do GitHub. A credencial do GitHub fica somente nos secrets do
Cloudflare; o aplicativo recebe apenas um token de entrada limitado por IP.

O plano gratuito do Cloudflare Workers é suficiente para o volume normal de relatos e fornece um
endereço `workers.dev`, portanto não é necessário comprar domínio.

## Implantação

1. Crie um Worker e um namespace KV em uma conta gratuita do Cloudflare:

   ```bash
   npm install
   npx wrangler login
   npx wrangler kv namespace create RATE_LIMIT
   cp wrangler.toml.example wrangler.toml
   ```

2. Coloque o ID retornado no `wrangler.toml` e grave dois secrets diferentes:

   ```bash
   npx wrangler secret put CLIENT_TOKEN
   npx wrangler secret put GITHUB_TOKEN
   npm run deploy
   ```

   `GITHUB_TOKEN` deve ser um token fine-grained restrito ao repositório alvo e somente com
   **Issues: Read and write**. `CLIENT_TOKEN` deve ser uma sequência aleatória; ele será embutido
   no aplicativo e, por isso, nunca deve ser uma credencial do GitHub.

3. Compile o aplicativo com o endereço do Worker e o mesmo token de entrada:

   ```bash
   JANJINHA_REPORT_API_URL=https://SEU-WORKER.workers.dev/v1/reports \
   JANJINHA_REPORT_API_TOKEN=SEU_CLIENT_TOKEN \
   cargo build --release
   ```

O Worker aceita um relato por minuto por endereço. Uma segunda tentativa dentro desse intervalo
bloqueia o endereço por cinco minutos. O corpo enviado ao GitHub é limitado a 60 KiB.

Se o repositório continuar privado, o relato ainda será criado, mas usuários anônimos não poderão
abrir a página da issue. Para que também consigam acompanhar o relato, o repositório precisa ser
público.
