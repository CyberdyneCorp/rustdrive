<script lang="ts">
	import { resolve } from '$app/paths';
</script>

<section class="not-found" data-testid="not-found">
	<h1>Not found</h1>
	<p>This folder does not exist, or you do not have access to it.</p>
	<a href={resolve('/')}>Back to your drives</a>
</section>
